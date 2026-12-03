// The glue to Portix only exists in the WebAssembly build; tests run the rest natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
//! Kubernetes for Portix: pick a context and a namespace, see the pods, open
//! a pod's logs. It runs the user's own kubectl, through Portix's
//! process:exec; extension.toml lists each command exactly, and all of them
//! only read.

mod files;
mod pods;

/// What kubectl said went wrong, short enough to read: its own message,
/// without the client library's log lines (`E1203 23:14:24.204709 …
/// memcache.go:265] …`), which repeat the same error several times.
pub(crate) fn short_error(stderr: &str) -> String {
    let is_log = |l: &str| {
        let b = l.as_bytes();
        b.len() > 5 && b"IWEF".contains(&b[0]) && b[1..5].iter().all(u8::is_ascii_digit) && b[5] == b' '
    };
    let mut kept: Vec<&str> = Vec::new();
    for line in stderr.lines().map(str::trim).filter(|l| !l.is_empty() && !is_log(l)) {
        if !kept.contains(&line) {
            kept.push(line);
        }
    }
    // Only log lines: the last one still says what failed.
    let text = if kept.is_empty() { stderr.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("kubectl failed").to_owned() } else { kept.join(" ") };
    let mut short: String = text.chars().take(400).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::short_error;

    #[test]
    fn keeps_kubectls_message_without_log_lines() {
        let stderr = "E1203 23:14:24.204709   47505 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list\"\n\
E1203 23:14:24.205256   47505 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list\"\n\
The connection to the server 127.0.0.1:36195 was refused - did you specify the right host or port?\n";
        assert_eq!(short_error(stderr), "The connection to the server 127.0.0.1:36195 was refused - did you specify the right host or port?");
    }

    #[test]
    fn only_log_lines_keeps_the_last_and_long_text_is_cut() {
        assert_eq!(short_error("E1203 23:14:24.1 1 x.go:1] a\nE1203 23:14:24.2 1 x.go:1] b\n"), "E1203 23:14:24.2 1 x.go:1] b");
        assert_eq!(short_error("error: same\nerror: same\n"), "error: same");
        assert!(short_error(&"x".repeat(1000)).ends_with('…'));
        assert_eq!(short_error(""), "kubectl failed");
    }
}

#[cfg(target_arch = "wasm32")]
mod extension {
    use std::cell::RefCell;

    use portix_extension::guest::portix::extension::{process, storage};
    use portix_extension::guest::{Guest, export_extension};
    use portix_extension::ui::{Node, TextStyle};

    use crate::files;
    use crate::pods::{self, COLUMNS, Pod};

    /// How many log lines a pod's logs show; extension.toml allows this one.
    const TAIL: &str = "500";

    /// Runs kubectl, with `--kubeconfig <file>` first for a context from an
    /// added file; its output, or what it said went wrong.
    fn kubectl(file: Option<&str>, args: &[&str]) -> Result<String, String> {
        let mut all: Vec<String> = file.map(|f| vec!["--kubeconfig".to_owned(), f.to_owned()]).unwrap_or_default();
        all.extend(args.iter().map(|a| a.to_string()));
        let out = process::run("kubectl", &all)?;
        if out.status == 0 { Ok(out.stdout) } else { Err(crate::short_error(&out.stderr)) }
    }

    pub struct Context {
        pub name: String,
        /// The added kubeconfig it comes from; None for the default kubeconfig.
        pub file: Option<String>,
        pub label: String,
    }

    /// The contexts of one kubeconfig, its current one first.
    fn contexts_of(file: Option<&str>) -> Result<Vec<Context>, String> {
        let current = kubectl(file, &["config", "current-context"]).unwrap_or_default().trim().to_owned();
        let mut names: Vec<String> = kubectl(file, &["config", "get-contexts", "-o", "name"])?.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
        names.sort_by_key(|n| *n != current);
        Ok(names.into_iter().map(|name| Context { label: files::label(&name, file), name, file: file.map(String::from) }).collect())
    }

    fn added_files() -> Vec<String> {
        files::parse(&storage::get(files::KEY).unwrap_or_default())
    }

    #[derive(Default)]
    struct State {
        loaded: bool,
        files: Vec<String>,
        contexts: Vec<Context>,
        /// The selected context's label.
        context: Option<String>,
        namespaces: Vec<String>,
        namespace: Option<String>,
        pods: Vec<Pod>,
        pod: Option<String>,
        logs: Option<Result<String, String>>,
        error: Option<String>,
        /// About adding or removing a file, shown above the rest.
        notice: Option<String>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    impl State {
        fn selected(&self) -> Option<&Context> {
            self.contexts.iter().find(|c| Some(&c.label) == self.context.as_ref())
        }

        fn file(&self) -> Option<String> {
            self.selected().and_then(|c| c.file.clone())
        }

        fn context(&self) -> String {
            self.selected().map(|c| c.name.clone()).unwrap_or_default()
        }

        /// Reads every kubeconfig again; keeps the selected context if it is still there.
        fn load(&mut self) {
            self.loaded = true;
            self.error = None;
            self.files = added_files();
            let mut list = Vec::new();
            // No ~/.kube/config is fine when files were added.
            match contexts_of(None) {
                Ok(c) => list.extend(c),
                Err(e) if self.files.is_empty() => {
                    self.error = Some(e);
                    return;
                }
                Err(_) => {}
            }
            for f in self.files.clone() {
                match contexts_of(Some(&f)) {
                    Ok(c) => list.extend(c),
                    Err(e) => self.notice = Some(format!("{}: {e}", files::short(&f))),
                }
            }
            if list.is_empty() {
                self.contexts.clear();
                self.error = Some("No kubeconfig has a context yet.".into());
                return;
            }
            if !list.iter().any(|c| Some(&c.label) == self.context.as_ref()) {
                self.context = list.first().map(|c| c.label.clone());
                self.namespace = Some("default".into());
            }
            self.contexts = list;
            self.load_namespaces();
            self.load_pods();
        }

        fn load_namespaces(&mut self) {
            // Some users may list pods in a namespace but not list namespaces: keep the one we have.
            let (file, ctx) = (self.file(), self.context());
            self.namespaces = kubectl(file.as_deref(), &["--context", &ctx, "get", "namespaces", "-o", "json"])
                .and_then(|b| pods::parse_namespaces(&b))
                .unwrap_or_else(|_| self.namespace.iter().cloned().collect());
        }

        fn load_pods(&mut self) {
            self.pod = None;
            self.logs = None;
            let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
            let (file, ctx) = (self.file(), self.context());
            match kubectl(file.as_deref(), &["--context", &ctx, "--namespace", &ns, "get", "pods", "-o", "json"]).and_then(|b| pods::parse_pods(&b)) {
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
            let (file, ctx) = (self.file(), self.context());
            self.logs = Some(kubectl(file.as_deref(), &["--context", &ctx, "--namespace", &ns, "logs", pod, "--container", &container, "--tail", TAIL]));
        }

        /// A file from the dialog: kept only if kubectl can read contexts from it.
        fn add_file(&mut self, path: &str) {
            if !files::usable(path) {
                return;
            }
            let found = match contexts_of(Some(path)) {
                Ok(c) if c.is_empty() => {
                    self.notice = Some(format!("{} has no contexts.", files::short(path)));
                    return;
                }
                Ok(c) => c,
                Err(e) => {
                    self.notice = Some(format!("{} is not a kubeconfig kubectl can read: {e}", files::short(path)));
                    return;
                }
            };
            let mut list = added_files();
            if !list.iter().any(|f| f == path) {
                list.push(path.to_owned());
            }
            if let Err(e) = storage::set(files::KEY, &files::store(&list)) {
                self.notice = Some(format!("Could not remember {}: {e}", files::short(path)));
                return;
            }
            self.notice = Some(format!("Added {}: {} context(s).", files::short(path), found.len()));
            self.context = found.first().map(|c| c.label.clone());
            self.namespace = Some("default".into());
            self.load();
        }

        fn remove_file(&mut self, index: usize) {
            let mut list = added_files();
            if index >= list.len() {
                return;
            }
            let gone = list.remove(index);
            match storage::set(files::KEY, &files::store(&list)) {
                Ok(()) => self.notice = Some(format!("Removed {}. The file itself is untouched.", files::short(&gone))),
                Err(e) => self.notice = Some(format!("Could not remove {}: {e}", files::short(&gone))),
            }
            self.load();
        }

        fn view(&self) -> Node {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let mut parts = vec![Node::row(vec![
                Node::Select {
                    id: "context".into(),
                    label: "Context".into(),
                    options: self.contexts.iter().map(|c| c.label.clone()).collect(),
                    selected: self.context.clone(),
                },
                Node::Select { id: "namespace".into(), label: "Namespace".into(), options: self.namespaces.clone(), selected: self.namespace.clone() },
                Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false },
                Node::File { id: "add-kubeconfig".into(), label: "Add kubeconfig…".into() },
            ])];
            if !self.files.is_empty() {
                let mut row = vec![Node::text("Added:", TextStyle::Muted)];
                row.extend(self.files.iter().enumerate().map(|(i, f)| Node::Button { id: format!("remove-kubeconfig-{i}"), label: format!("Remove {}", files::short(f)), primary: false }));
                parts.push(Node::row(row));
            }
            if let Some(n) = &self.notice {
                parts.push(Node::text(n.clone(), TextStyle::Muted));
            }
            if let Some(e) = &self.error {
                parts.push(Node::Empty {
                    title: "Cannot read the cluster".into(),
                    text: format!("{e} Check that kubectl works in a terminal with this context, or add a kubeconfig file (from Rancher, k3s or your cloud), then Refresh."),
                });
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
            STATE.with_borrow_mut(|s| {
                // A notice is about the last thing done; the next action clears it.
                s.notice = None;
                match id.as_str() {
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
                    "refresh" => s.load(),
                    "pods" => s.load_logs(&value),
                    "close-logs" => {
                        s.pod = None;
                        s.logs = None;
                    }
                    "add-kubeconfig" => s.add_file(&value),
                    other => {
                        if let Some(i) = other.strip_prefix("remove-kubeconfig-").and_then(|i| i.parse().ok()) {
                            s.remove_file(i);
                        }
                    }
                }
            })
        }
    }

    export_extension!(Kubernetes);
}
