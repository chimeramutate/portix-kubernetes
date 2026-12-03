// The glue to Portix only exists in the WebAssembly build; tests run the rest natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
//! Kubernetes for Portix: pick a context and a namespace, see the pods, open
//! a pod's logs. It runs the user's own kubectl, through Portix's
//! process:exec; extension.toml lists each command exactly, and all of them
//! only read.

mod pods;

#[cfg(target_arch = "wasm32")]
mod extension {
    use std::cell::RefCell;

    use portix_extension::guest::portix::extension::process;
    use portix_extension::guest::{Guest, export_extension};
    use portix_extension::ui::{Node, TextStyle};

    use crate::pods::{self, COLUMNS, Pod};

    /// How many log lines a pod's logs show; extension.toml allows this one.
    const TAIL: &str = "500";

    /// Runs kubectl; its output, or what it said went wrong.
    fn kubectl(args: &[&str]) -> Result<String, String> {
        let out = process::run("kubectl", &args.iter().map(|a| a.to_string()).collect::<Vec<_>>())?;
        if out.status == 0 { Ok(out.stdout) } else { Err(out.stderr.trim().to_owned()) }
    }

    pub struct Context {
        pub name: String,
    }

    fn contexts() -> Result<Vec<Context>, String> {
        let current = kubectl(&["config", "current-context"]).unwrap_or_default().trim().to_owned();
        let mut names: Vec<String> = kubectl(&["config", "get-contexts", "-o", "name"])?.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
        names.sort_by_key(|n| *n != current);
        Ok(names.into_iter().map(|name| Context { name }).collect())
    }

    #[derive(Default)]
    struct State {
        loaded: bool,
        contexts: Vec<Context>,
        context: Option<String>,
        namespaces: Vec<String>,
        namespace: Option<String>,
        pods: Vec<Pod>,
        pod: Option<String>,
        logs: Option<Result<String, String>>,
        error: Option<String>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    impl State {
        fn context(&self) -> &str {
            self.context.as_deref().unwrap_or_default()
        }

        fn load(&mut self) {
            self.loaded = true;
            self.error = None;
            match contexts() {
                Ok(list) if list.is_empty() => self.error = Some("The kubeconfig has no contexts.".into()),
                Ok(list) => {
                    self.context = list.first().map(|c| c.name.clone());
                    self.namespace = Some("default".into());
                    self.contexts = list;
                    self.load_namespaces();
                    self.load_pods();
                }
                Err(e) => self.error = Some(e),
            }
        }

        fn load_namespaces(&mut self) {
            // Some users may list pods in a namespace but not list namespaces: keep the one we have.
            self.namespaces = kubectl(&["--context", self.context(), "get", "namespaces", "-o", "json"])
                .and_then(|b| pods::parse_namespaces(&b))
                .unwrap_or_else(|_| self.namespace.iter().cloned().collect());
        }

        fn load_pods(&mut self) {
            self.pod = None;
            self.logs = None;
            let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
            match kubectl(&["--context", self.context(), "--namespace", &ns, "get", "pods", "-o", "json"]).and_then(|b| pods::parse_pods(&b)) {
                Ok(p) => {
                    self.pods = p;
                    self.error = None;
                }
                Err(e) => {
                    self.pods.clear();
                    self.error = Some(e);
                }
            }
        }

        fn load_logs(&mut self, pod: &str) {
            self.pod = Some(pod.to_owned());
            let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
            let container = self.pods.iter().find(|p| p.name == pod).and_then(|p| p.containers.first().cloned()).unwrap_or_default();
            self.logs = Some(kubectl(&["--context", self.context(), "--namespace", &ns, "logs", pod, "--container", &container, "--tail", TAIL]));
        }

        fn view(&self) -> Node {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let mut parts = vec![Node::row(vec![
                Node::Select {
                    id: "context".into(),
                    label: "Context".into(),
                    options: self.contexts.iter().map(|c| c.name.clone()).collect(),
                    selected: self.context.clone(),
                },
                Node::Select { id: "namespace".into(), label: "Namespace".into(), options: self.namespaces.clone(), selected: self.namespace.clone() },
                Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false },
            ])];
            if let Some(e) = &self.error {
                parts.push(Node::Empty { title: "Cannot read the cluster".into(), text: format!("{e} Check that kubectl works in a terminal with this context, then Refresh.") });
                return Node::column(parts);
            }
            if self.pods.is_empty() {
                parts.push(Node::Empty {
                    title: "No pods here".into(),
                    text: format!("{} has no pods in this context. Pick another namespace.", self.namespace.as_deref().unwrap_or("This namespace")),
                });
                return Node::column(parts);
            }
            parts.push(Node::text(format!("{} pods", self.pods.len()), TextStyle::Muted));
            parts.push(Node::Table {
                id: "pods".into(),
                columns: COLUMNS.iter().map(|c| c.to_string()).collect(),
                rows: self.pods.iter().map(|p| p.row(now)).collect(),
                selected: self.pod.clone(),
            });
            if let (Some(pod), Some(logs)) = (&self.pod, &self.logs) {
                parts.push(Node::row(vec![
                    Node::text(format!("Logs: {pod} (last {TAIL} lines)"), TextStyle::Title),
                    Node::Button { id: "close-logs".into(), label: "Close".into(), primary: false },
                ]));
                parts.push(match logs {
                    Ok(text) if text.is_empty() => Node::text("No log lines yet.", TextStyle::Muted),
                    Ok(text) => Node::Log { text: text.clone() },
                    Err(e) => Node::text(e.clone(), TextStyle::Error),
                });
            }
            Node::column(parts)
        }
    }

    struct Kubernetes;

    impl Guest for Kubernetes {
        fn render(_view: String) -> String {
            STATE.with_borrow_mut(|s| {
                if !s.loaded {
                    s.load();
                }
                s.view().to_json()
            })
        }

        fn event(_view: String, id: String, value: String) {
            STATE.with_borrow_mut(|s| match id.as_str() {
                "context" => {
                    s.namespace = Some("default".into());
                    s.context = Some(value);
                    s.load_namespaces();
                    s.load_pods();
                }
                "namespace" => {
                    s.namespace = Some(value);
                    s.load_pods();
                }
                "refresh" if s.contexts.is_empty() => s.load(),
                "refresh" => s.load_pods(),
                "pods" => s.load_logs(&value),
                "close-logs" => {
                    s.pod = None;
                    s.logs = None;
                }
                _ => {}
            })
        }
    }

    export_extension!(Kubernetes);
}
