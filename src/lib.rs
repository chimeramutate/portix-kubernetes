// The glue to Portix only exists in the WebAssembly build; tests run the rest natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
//! Kubernetes for Portix: pick a context and a namespace, see the pods, open
//! a pod's logs. It runs the user's own kubectl, through Portix's
//! process:exec; extension.toml lists each command exactly, and all of them
//! only read.

mod files;
mod logs;
mod sources;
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

    use portix_extension::guest::portix::extension::{files as private_files, process, storage};
    use portix_extension::guest::{Guest, export_extension};
    use portix_extension::ui::{Field, Node, TextStyle};

    use portix_extension::ui::Row;

    use crate::pods::{self, Pod};
    use crate::{files, logs, sources};

    /// Where a context lives, and so how kubectl is run for it.
    #[derive(Clone, PartialEq)]
    enum Source {
        /// `~/.kube/config` (or $KUBECONFIG) on this computer.
        Default,
        /// A kubeconfig file the user added: `kubectl --kubeconfig <file>`.
        File(String),
        /// A kubeconfig Portix wrote after a Rancher login.
        Rancher(String),
        /// kubectl on a server, through the system's ssh.
        Ssh(String),
    }

    /// Runs kubectl for `source`; its output, or what went wrong.
    fn kubectl(source: &Source, args: &[&str]) -> Result<String, String> {
        let (command, all): (&str, Vec<String>) = match source {
            Source::Default => ("kubectl", args.iter().map(|a| a.to_string()).collect()),
            Source::File(f) | Source::Rancher(f) => ("kubectl", ["--kubeconfig", f.as_str()].iter().chain(args).map(|a| a.to_string()).collect()),
            Source::Ssh(host) => {
                // Every word reaches the server's shell: names must be plain words.
                // The fixed flags (`-o`, `--context`) are the manifest's own; Portix
                // checks the names again against its `?` patterns.
                if let Some(bad) = args.iter().find(|a| !a.starts_with('-') && !sources::safe_word(a)) {
                    return Err(format!("\"{bad}\" cannot be sent over SSH safely."));
                }
                ("ssh", sources::ssh_args(host, args))
            }
        };
        let out = process::run(command, &all)?;
        if out.status == 0 { Ok(out.stdout) } else { Err(crate::short_error(&out.stderr)) }
    }

    pub struct Context {
        pub name: String,
        source: Source,
        pub label: String,
    }

    fn label(name: &str, source: &Source, servers: &[String]) -> String {
        match source {
            Source::Default => name.to_owned(),
            Source::File(f) => files::label(name, Some(f)),
            Source::Rancher(_) => format!("{name} (Rancher)"),
            Source::Ssh(h) => format!("{name} (via {})", sources::ssh_label(h, servers.iter().position(|s| s == h).unwrap_or(0))),
        }
    }

    /// The contexts of one source, its current one first.
    fn contexts_of(source: &Source, servers: &[String]) -> Result<Vec<Context>, String> {
        let current = kubectl(source, &["config", "current-context"]).unwrap_or_default().trim().to_owned();
        let mut names: Vec<String> = kubectl(source, &["config", "get-contexts", "-o", "name"])?.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
        names.sort_by_key(|n| *n != current);
        Ok(names.into_iter().map(|name| Context { label: label(&name, source, servers), name, source: source.clone() }).collect())
    }

    fn list(key: &str) -> Vec<String> {
        files::parse(&storage::get(key).unwrap_or_default())
    }

    fn save(key: &str, items: &[String]) -> Result<(), String> {
        storage::set(key, &files::store(items))
    }

    /// Which form is open under the buttons.
    #[derive(Clone, Copy, PartialEq)]
    enum Panel {
        Ssh,
        Rancher,
    }

    #[derive(Default)]
    struct State {
        loaded: bool,
        files: Vec<String>,
        servers: Vec<String>,
        rancher: Vec<String>,
        contexts: Vec<Context>,
        /// The selected context's label.
        context: Option<String>,
        namespaces: Vec<String>,
        namespace: Option<String>,
        pods: Vec<Pod>,
        pod: Option<String>,
        container: Option<String>,
        /// One of `logs::WINDOWS`.
        window: String,
        /// The time typed for "From a time…", as RFC 3339.
        from: Option<String>,
        live: bool,
        /// The pod's log lines, with their timestamps, or why there are none.
        logs: Option<Result<Vec<String>, String>>,
        error: Option<String>,
        /// About the last thing added or removed, shown above the rest.
        notice: Option<String>,
        panel: Option<Panel>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    impl State {
        fn selected(&self) -> Option<&Context> {
            self.contexts.iter().find(|c| Some(&c.label) == self.context.as_ref())
        }

        fn source(&self) -> Source {
            self.selected().map_or(Source::Default, |c| c.source.clone())
        }

        fn context(&self) -> String {
            self.selected().map(|c| c.name.clone()).unwrap_or_default()
        }

        /// Reads every source again; keeps the selected context if it is still there.
        fn load(&mut self) {
            self.loaded = true;
            if self.window.is_empty() {
                self.window = logs::WINDOWS[0].into();
            }
            self.error = None;
            self.files = list(files::KEY);
            self.servers = list(sources::SSH_KEY);
            self.rancher = list(sources::RANCHER_KEY);
            let added = !(self.files.is_empty() && self.servers.is_empty() && self.rancher.is_empty());
            let mut all = Vec::new();
            // No ~/.kube/config is fine when something else was added.
            match contexts_of(&Source::Default, &self.servers) {
                Ok(c) => all.extend(c),
                Err(e) if !added => {
                    self.error = Some(e);
                    return;
                }
                Err(_) => {}
            }
            let others = self.files.iter().map(|f| Source::File(f.clone())).chain(self.rancher.iter().map(|f| Source::Rancher(f.clone()))).chain(self.servers.iter().map(|h| Source::Ssh(h.clone())));
            for source in others.collect::<Vec<_>>() {
                match contexts_of(&source, &self.servers) {
                    Ok(c) => all.extend(c),
                    Err(e) => self.notice = Some(e),
                }
            }
            if all.is_empty() {
                self.contexts.clear();
                self.error = Some("No context yet.".into());
                return;
            }
            if !all.iter().any(|c| Some(&c.label) == self.context.as_ref()) {
                self.context = all.first().map(|c| c.label.clone());
                self.namespace = Some("default".into());
            }
            self.contexts = all;
            self.load_namespaces();
            self.load_pods();
        }

        fn load_namespaces(&mut self) {
            // Some users may list pods in a namespace but not list namespaces: keep the one we have.
            let (source, ctx) = (self.source(), self.context());
            self.namespaces = kubectl(&source, &["--context", &ctx, "get", "namespaces", "-o", "json"])
                .and_then(|b| pods::parse_namespaces(&b))
                .unwrap_or_else(|_| self.namespace.iter().cloned().collect());
        }

        fn load_pods(&mut self) {
            self.pod = None;
            self.logs = None;
            self.live = false;
            let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
            let (source, ctx) = (self.source(), self.context());
            match kubectl(&source, &["--context", &ctx, "--namespace", &ns, "get", "pods", "-o", "json"]).and_then(|b| pods::parse_pods(&b)) {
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

        fn open_pod(&mut self, pod: &str) {
            self.pod = Some(pod.to_owned());
            self.container = self.pods.iter().find(|p| p.name == pod).and_then(|p| p.containers.first().cloned());
            self.load_logs();
        }

        /// kubectl logs for the selected pod and container, with `window`.
        fn logs_since(&self, window: &[String]) -> Result<String, String> {
            let (Some(pod), Some(container)) = (&self.pod, &self.container) else { return Err("This pod has no container.".into()) };
            let ns = self.namespace.clone().unwrap_or_else(|| "default".into());
            let (source, ctx) = (self.source(), self.context());
            let mut args = vec!["--context", &ctx, "--namespace", &ns, "logs", pod, "--container", container, "--timestamps"];
            args.extend(window.iter().map(String::as_str));
            kubectl(&source, &args)
        }

        /// The log again, from the time chosen.
        fn load_logs(&mut self) {
            if self.window == logs::FROM && self.from.is_none() {
                self.logs = None;
                return;
            }
            let window = logs::window_args(&self.window, self.from.as_deref());
            self.logs = Some(self.logs_since(&window).map(|text| {
                let mut lines = Vec::new();
                logs::merge(&mut lines, &text);
                lines
            }));
        }

        /// A live log's tick: the lines since the newest one shown.
        fn follow(&mut self) {
            let Some(Ok(lines)) = &self.logs else { return };
            let window: Vec<String> = match logs::last_time(lines) {
                Some(t) => vec!["--since-time".into(), t.into(), "--tail".into(), logs::LINES_ARG.into()],
                None => vec!["--since".into(), "5s".into(), "--tail".into(), logs::LINES_ARG.into()],
            };
            match self.logs_since(&window) {
                Ok(text) => {
                    if let Some(Ok(lines)) = &mut self.logs {
                        logs::merge(lines, &text);
                    }
                }
                // The pod went away or the cluster stopped answering: stop following and say why.
                Err(e) => {
                    self.live = false;
                    self.notice = Some(format!("Live log stopped: {e}"));
                }
            }
        }

        /// Selects the first context of a source just added.
        fn added(&mut self, notice: String, first: Option<String>) {
            self.notice = Some(notice);
            self.context = first;
            self.namespace = Some("default".into());
            self.panel = None;
            self.load();
        }

        /// A file from the dialog: kept only if kubectl can read contexts from it.
        fn add_file(&mut self, path: &str) {
            if !files::usable(path) {
                return;
            }
            let source = Source::File(path.to_owned());
            let found = match contexts_of(&source, &self.servers) {
                Ok(c) if c.is_empty() => return self.notice = Some(format!("{} has no contexts.", files::short(path))),
                Ok(c) => c,
                Err(e) => return self.notice = Some(format!("{} is not a kubeconfig kubectl can read: {e}", files::short(path))),
            };
            let mut items = list(files::KEY);
            if !items.iter().any(|f| f == path) {
                items.push(path.to_owned());
            }
            if let Err(e) = save(files::KEY, &items) {
                return self.notice = Some(format!("Could not remember {}: {e}", files::short(path)));
            }
            self.added(format!("Added {}: {} context(s).", files::short(path), found.len()), found.first().map(|c| c.label.clone()));
        }

        /// A server from the SSH form: kept only if kubectl answers there.
        fn add_server(&mut self, form: &str) {
            let host = field(form, "host");
            if !sources::safe_word(&host) {
                return self.notice = Some("Type a host from ~/.ssh/config, or user@host. It cannot start with - or hold spaces.".into());
            }
            let mut servers = list(sources::SSH_KEY);
            if !servers.contains(&host) {
                servers.push(host.clone());
            }
            let source = Source::Ssh(host.clone());
            let found = match contexts_of(&source, &servers) {
                Ok(c) if c.is_empty() => return self.notice = Some("kubectl on that server has no contexts.".into()),
                Ok(c) => c,
                Err(e) => return self.notice = Some(format!("Could not run kubectl over SSH: {e} Portix's SSH uses your keys and ssh-agent only; check that `ssh {}` works in a terminal without a password.", if host.contains('@') { "user@host" } else { &host })),
            };
            if let Err(e) = save(sources::SSH_KEY, &servers) {
                return self.notice = Some(format!("Could not remember the server: {e}"));
            }
            self.added(format!("Added a server: {} context(s).", found.len()), found.first().map(|c| c.label.clone()));
        }

        /// Logs in to Rancher with the form's address and token: lists the
        /// clusters it allows and writes a private kubeconfig for each.
        fn rancher_login(&mut self, form: &str) {
            let url = match sources::rancher_url(&field(form, "url")) {
                Ok(u) => u,
                Err(e) => return self.notice = Some(e),
            };
            let token = field(form, "token");
            if !sources::token_ok(&token) {
                return self.notice = Some("Paste an API token from Rancher → Account → API Keys.".into());
            }
            let api = match private_files::write("rancher-api.yaml", &sources::kubeconfig(&url, "rancher", &token)) {
                Ok(p) => p,
                Err(e) => return self.notice = Some(format!("Could not keep the login: {e}")),
            };
            let answer = kubectl(&Source::Rancher(api), &["get", "--raw", "/v3/clusters"]);
            let _ = private_files::remove("rancher-api.yaml");
            let clusters = match answer.and_then(|j| sources::parse_clusters(&j)) {
                Ok(c) if c.is_empty() => return self.notice = Some("This token sees no clusters in Rancher.".into()),
                Ok(c) => c,
                Err(e) => return self.notice = Some(format!("Rancher did not accept the login: {e}")),
            };
            let mut written = list(sources::RANCHER_KEY);
            let mut first = None;
            for c in &clusters {
                let server = format!("{url}/k8s/clusters/{}", c.id);
                match private_files::write(&sources::file_name(&c.id), &sources::kubeconfig(&server, &c.name, &token)) {
                    Ok(path) => {
                        first.get_or_insert_with(|| format!("{} (Rancher)", c.name));
                        if !written.contains(&path) {
                            written.push(path);
                        }
                    }
                    Err(e) => return self.notice = Some(format!("Could not keep the login: {e}")),
                }
            }
            if let Err(e) = save(sources::RANCHER_KEY, &written) {
                return self.notice = Some(format!("Could not remember the login: {e}"));
            }
            self.added(format!("Logged in to Rancher: {} cluster(s).", clusters.len()), first);
        }

        fn remove_file(&mut self, index: usize) {
            let mut items = list(files::KEY);
            if index < items.len() {
                let gone = items.remove(index);
                self.notice = Some(match save(files::KEY, &items) {
                    Ok(()) => format!("Removed {}. The file itself is untouched.", files::short(&gone)),
                    Err(e) => format!("Could not remove {}: {e}", files::short(&gone)),
                });
            }
            self.load();
        }

        fn remove_server(&mut self, index: usize) {
            let mut items = list(sources::SSH_KEY);
            if index < items.len() {
                items.remove(index);
                self.notice = Some(match save(sources::SSH_KEY, &items) {
                    Ok(()) => "Removed the server.".into(),
                    Err(e) => format!("Could not remove the server: {e}"),
                });
            }
            self.load();
        }

        /// Logs out of Rancher: its kubeconfigs, with the token in them, are deleted.
        fn rancher_logout(&mut self) {
            for path in list(sources::RANCHER_KEY) {
                let _ = private_files::remove(files::short(&path));
            }
            self.notice = Some(match save(sources::RANCHER_KEY, &[]) {
                Ok(()) => "Logged out of Rancher; its token is deleted from this computer.".into(),
                Err(e) => format!("Could not log out: {e}"),
            });
            self.load();
        }

        /// The list at the left: where the pods come from, and the pods.
        fn side(&self, now: i64) -> Vec<Node> {
            let mut parts = vec![
                Node::row(vec![
                    Node::Select {
                        id: "context".into(),
                        label: "Context".into(),
                        options: self.contexts.iter().map(|c| c.label.clone()).collect(),
                        selected: self.context.clone(),
                    },
                    Node::Select { id: "namespace".into(), label: "Namespace".into(), options: self.namespaces.clone(), selected: self.namespace.clone() },
                    Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false },
                ]),
                Node::row(vec![
                    Node::File { id: "add-kubeconfig".into(), label: "Add kubeconfig…".into() },
                    Node::Button { id: "show-ssh".into(), label: "Via SSH…".into(), primary: self.panel == Some(Panel::Ssh) },
                    Node::Button { id: "show-rancher".into(), label: "Rancher…".into(), primary: self.panel == Some(Panel::Rancher) },
                ]),
            ];
            match self.panel {
                Some(Panel::Ssh) => {
                    parts.push(Node::text("Runs kubectl on the server with your computer's ssh: your keys, ssh-agent and ~/.ssh/config. Password logins are not used.", TextStyle::Muted));
                    parts.push(Node::Form {
                        id: "ssh-form".into(),
                        fields: vec![Field { name: "host".into(), label: "SSH host".into(), placeholder: "an alias from ~/.ssh/config, or user@host".into(), secret: false }],
                        submit: "Add server".into(),
                    });
                }
                Some(Panel::Rancher) => {
                    parts.push(Node::text("Create a token in Rancher under Account → API Keys. It is kept on this computer, readable by you only, until you log out.", TextStyle::Muted));
                    parts.push(Node::Form {
                        id: "rancher-form".into(),
                        fields: vec![
                            Field { name: "url".into(), label: "Rancher address".into(), placeholder: "https://rancher.example.com".into(), secret: false },
                            Field { name: "token".into(), label: "API token".into(), placeholder: String::new(), secret: true },
                        ],
                        submit: "Log in".into(),
                    });
                }
                None => {}
            }
            let mut added: Vec<Node> = Vec::new();
            added.extend(self.files.iter().enumerate().map(|(i, f)| Node::Button { id: format!("remove-kubeconfig-{i}"), label: format!("Remove {}", files::short(f)), primary: false }));
            added.extend(self.servers.iter().enumerate().map(|(i, h)| Node::Button { id: format!("remove-ssh-{i}"), label: format!("Remove {}", sources::ssh_label(h, i)), primary: false }));
            if !self.rancher.is_empty() {
                added.push(Node::Button { id: "rancher-logout".into(), label: "Log out of Rancher".into(), primary: false });
            }
            if !added.is_empty() {
                added.insert(0, Node::text("Added:", TextStyle::Muted));
                parts.push(Node::row(added));
            }
            if let Some(n) = &self.notice {
                parts.push(Node::text(n.clone(), TextStyle::Muted));
            }
            if let Some(e) = &self.error {
                parts.push(Node::Empty {
                    title: "Cannot read the cluster".into(),
                    text: format!("{e} Check that kubectl works with this context, or add one: a kubeconfig file, a server over SSH or a Rancher login. Then Refresh."),
                });
            } else if self.pods.is_empty() {
                parts.push(Node::Empty {
                    title: "No pods here".into(),
                    text: format!("{} has no pods in this context. Pick another namespace.", self.namespace.as_deref().unwrap_or("This namespace")),
                });
            } else {
                parts.push(Node::Table {
                    id: "pods".into(),
                    columns: vec![format!("Pods ({})", self.pods.len()), "Status".into()],
                    rows: self.pods.iter().map(|p| {
                        let row = p.row(now);
                        Row { cells: row.cells.into_iter().take(2).collect(), ..row }
                    }).collect(),
                    selected: self.pod.clone(),
                    search: Some("Search pods".into()),
                });
            }
            parts
        }

        /// The selected pod's log, with its container, time and live controls.
        fn main(&self, now: i64) -> Vec<Node> {
            let Some(pod) = self.pod.as_ref().and_then(|name| self.pods.iter().find(|p| &p.name == name)) else {
                return vec![Node::Empty { title: "Pick a pod".into(), text: "Its log shows here. Search the list to find one.".into() }];
            };
            let row = pod.row(now);
            let mut parts = vec![
                Node::text(pod.name.clone(), TextStyle::Title),
                Node::text(format!("{} · ready {} · {} restarts · {} old · node {}", pod.status, pod.ready, pod.restarts, row.cells[4], if pod.node.is_empty() { "none" } else { &pod.node }), TextStyle::Muted),
                Node::row(vec![
                    Node::Select { id: "container".into(), label: "Container".into(), options: pod.containers.clone(), selected: self.container.clone() },
                    Node::Select { id: "window".into(), label: "Time (UTC)".into(), options: logs::WINDOWS.iter().map(|w| w.to_string()).collect(), selected: Some(self.window.clone()) },
                    Node::Button { id: "live".into(), label: if self.live { "Live: on".into() } else { "Live: off".into() }, primary: self.live },
                ]),
            ];
            if self.window == logs::FROM {
                parts.push(Node::Form {
                    id: "from".into(),
                    fields: vec![Field { name: "time".into(), label: "From (UTC)".into(), placeholder: self.from.clone().unwrap_or_else(|| "2026-12-04 09:30".into()), secret: false }],
                    submit: "Show".into(),
                });
            }
            parts.push(match &self.logs {
                None => Node::text("Type a time to show the log from.", TextStyle::Muted),
                Some(Ok(lines)) if lines.is_empty() && !self.live => Node::Empty { title: "No log lines".into(), text: "Nothing was written in this time. Pick a longer time, or turn Live on to wait for new lines.".into() },
                Some(Ok(lines)) => Node::Log { text: logs::shown(lines), follow: self.live.then(|| "tick".into()) },
                Some(Err(e)) => Node::text(e.clone(), TextStyle::Error),
            });
            parts
        }

        fn view(&self) -> Node {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            Node::Split { side: self.side(now), main: self.main(now) }
        }
    }

    /// One field of a sent form (a JSON object of strings).
    fn field(form: &str, name: &str) -> String {
        serde_json::from_str::<serde_json::Value>(form).ok().and_then(|v| v.get(name)?.as_str().map(|s| s.trim().to_owned())).unwrap_or_default()
    }

    fn index(id: &str, prefix: &str) -> Option<usize> {
        id.strip_prefix(prefix)?.parse().ok()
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
                if id != "tick" {
                    s.notice = None;
                }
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
                    "pods" => s.open_pod(&value),
                    "container" => {
                        s.container = Some(value);
                        s.load_logs();
                    }
                    "window" => {
                        s.window = value;
                        s.load_logs();
                    }
                    "from" => match logs::parse_from(&field(&value, "time")) {
                        Ok(t) => {
                            s.from = Some(t);
                            s.load_logs();
                        }
                        Err(e) => s.notice = Some(e),
                    },
                    "live" => s.live = !s.live,
                    "tick" if s.live => s.follow(),
                    "tick" => {}
                    "add-kubeconfig" => s.add_file(&value),
                    "show-ssh" => s.panel = if s.panel == Some(Panel::Ssh) { None } else { Some(Panel::Ssh) },
                    "show-rancher" => s.panel = if s.panel == Some(Panel::Rancher) { None } else { Some(Panel::Rancher) },
                    "ssh-form" => s.add_server(&value),
                    "rancher-form" => s.rancher_login(&value),
                    "rancher-logout" => s.rancher_logout(),
                    other => {
                        if let Some(i) = index(other, "remove-kubeconfig-") {
                            s.remove_file(i);
                        } else if let Some(i) = index(other, "remove-ssh-") {
                            s.remove_server(i);
                        }
                    }
                }
            })
        }
    }

    export_extension!(Kubernetes);
}
