// The glue to Portix only exists in the WebAssembly build; tests run the rest natively.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
//! Kubernetes for Portix, as Portix shows it: pick a server, watch it connect,
//! then pick a context and a namespace, see the pods, open
//! a pod's logs. It runs the user's own kubectl, through Portix's
//! process:exec; extension.toml lists each command exactly, and all of them
//! only read.

mod files;
mod logs;
mod sources;
mod pods;
mod profiles;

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

    use portix_extension::guest::portix::extension::{files as private_files, process, ssh, storage};
    use portix_extension::guest::{Guest, export_extension};
    use portix_extension::ui::{Card, Field, Node, Row, Status, Step, StepState, Tab, TextStyle};

    use crate::pods::{self, Pod};
    use crate::profiles::{self, Kind, Profile};
    use crate::{files, logs, sources};

    /// Where kubectl runs, and with which kubeconfig.
    #[derive(Clone)]
    enum Source {
        /// `~/.kube/config` (or $KUBECONFIG) on this computer.
        Default,
        /// A kubeconfig file: `kubectl --kubeconfig <file>`, also the ones a Rancher login wrote.
        File(String),
        /// kubectl on a server, over the SSH profile with this id.
        Server(String),
    }

    /// Runs kubectl for `source`; its output, or what went wrong.
    fn kubectl(source: &Source, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let all = match source {
            Source::Default => args,
            Source::File(f) => ["--kubeconfig".to_owned(), f.clone()].into_iter().chain(args).collect(),
            // Portix quotes each argument for the server's shell.
            Source::Server(id) => return ssh::run(id, "kubectl", &args).map_err(|e| crate::short_error(&e)),
        };
        let out = process::run("kubectl", &all)?;
        if out.status == 0 { Ok(out.stdout) } else { Err(crate::short_error(&out.stderr)) }
    }

    /// What a card opens: this computer, an SSH profile, or a saved connection.
    #[derive(Clone, PartialEq)]
    enum Target {
        Local,
        Server { id: String, name: String },
        Saved(String),
    }

    impl Target {
        fn name(&self) -> String {
            match self {
                Target::Local => profiles::LOCAL.into(),
                Target::Server { name, .. } => name.clone(),
                Target::Saved(n) => n.clone(),
            }
        }
    }

    struct Context {
        name: String,
        source: Source,
    }

    /// The contexts of one source, its current one first.
    fn contexts_of(source: &Source) -> Result<Vec<Context>, String> {
        let current = kubectl(source, &["config", "current-context"]).unwrap_or_default().trim().to_owned();
        let mut names: Vec<String> = kubectl(source, &["config", "get-contexts", "-o", "name"])?.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
        names.sort_by_key(|n| *n != current);
        Ok(names.into_iter().map(|name| Context { name, source: source.clone() }).collect())
    }

    fn saved() -> Vec<Profile> {
        profiles::parse(&storage::get(profiles::KEY).unwrap_or_default())
    }

    fn save(all: &[Profile]) -> Result<(), String> {
        storage::set(profiles::KEY, &profiles::store(all))
    }

    /// The new-connection form, when open: its type, and the file picked for a kubeconfig.
    struct NewForm {
        kind: Kind,
        file: Option<String>,
    }

    #[derive(Default)]
    struct State {
        loaded: bool,
        /// The SSH profiles the user allowed this extension, as (id, name, group).
        servers: Vec<(String, String, String)>,
        profiles: Vec<Profile>,
        form: Option<NewForm>,
        /// What is open; none is the server list.
        target: Option<Target>,
        /// The connect steps, while the connection failed.
        steps: Option<Vec<Step>>,
        contexts: Vec<Context>,
        context: Option<String>,
        namespaces: Vec<String>,
        namespace: Option<String>,
        /// The pods of `namespace`, listed at the left.
        pods: Vec<Pod>,
        tabs: Vec<LogTab>,
        active: usize,
        next_tab: u32,
        /// About the last thing done, shown above the rest.
        notice: Option<String>,
    }

    /// A log tab: every pod of a namespace, or one pod.
    struct LogTab {
        id: u32,
        namespace: String,
        /// None: every pod of the namespace.
        pod: Option<String>,
        container: Option<String>,
        /// One of `logs::WINDOWS`.
        window: String,
        /// The time typed for "From a time…", as RFC 3339.
        from: Option<String>,
        live: bool,
        /// The log lines, with their timestamps, or why there are none.
        logs: Option<Result<Vec<String>, String>>,
    }

    impl LogTab {
        fn new(id: u32, namespace: String) -> LogTab {
            LogTab { id, namespace, pod: None, container: None, window: logs::WINDOWS[0].into(), from: None, live: false, logs: None }
        }

        fn label(&self) -> String {
            match &self.pod {
                Some(p) => p.clone(),
                None => format!("All pods · {}", self.namespace),
            }
        }
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    fn step(label: &str, done: Result<String, String>) -> Step {
        match done {
            Ok(detail) => Step { label: label.into(), state: StepState::Done, detail },
            Err(detail) => Step { label: label.into(), state: StepState::Failed, detail },
        }
    }

    fn waiting(label: &str) -> Step {
        Step { label: label.into(), state: StepState::Waiting, detail: String::new() }
    }

    impl State {
        fn selected(&self) -> Option<&Context> {
            self.contexts.iter().find(|c| Some(&c.name) == self.context.as_ref())
        }

        fn source(&self) -> Source {
            self.selected().map_or(Source::Default, |c| c.source.clone())
        }

        fn context(&self) -> String {
            self.context.clone().unwrap_or_default()
        }

        fn saved_profile(&self) -> Option<&Profile> {
            match &self.target {
                Some(Target::Saved(n)) => self.profiles.iter().find(|p| &p.name == n),
                _ => None,
            }
        }

        /// Back to the server list, reading it again.
        fn list(&mut self) {
            self.loaded = true;
            self.target = None;
            self.steps = None;
            self.tabs.clear();
            self.servers = ssh::profiles().into_iter().map(|p| (p.id, p.name, p.group)).collect();
            self.profiles = saved();
        }

        /// The card clicked, by its id.
        fn target_of(&self, card: &str) -> Option<Target> {
            if card == "local" {
                return Some(Target::Local);
            }
            if let Some(id) = card.strip_prefix("ssh:") {
                return self.servers.iter().find(|s| s.0 == id).map(|s| Target::Server { id: s.0.clone(), name: s.1.clone() });
            }
            let name = card.strip_prefix("conn:")?;
            self.profiles.iter().any(|p| p.name == name).then(|| Target::Saved(name.to_owned()))
        }

        /// Connects as Portix does: the server, then kubectl, then the
        /// cluster. All done opens the pods; a failed step stays on screen.
        fn connect(&mut self, target: Target) {
            self.form = None;
            self.target = Some(target.clone());
            self.steps = None;
            self.contexts.clear();
            self.context = None;
            self.namespaces.clear();
            self.pods.clear();
            self.tabs.clear();

            let labels = ["Server", "kubectl", "Cluster"];
            let fail = |s: &mut State, mut done: Vec<Step>| {
                done.extend(labels[done.len()..].iter().map(|l| waiting(l)));
                s.steps = Some(done);
            };
            let mut done = Vec::new();

            let (sources, client) = match &target {
                Target::Local => (vec![Source::Default], Source::Default),
                Target::Server { id, .. } => (vec![Source::Server(id.clone())], Source::Server(id.clone())),
                Target::Saved(name) => match self.profiles.iter().find(|p| &p.name == name) {
                    Some(p) if p.kind == Kind::Rancher => (p.files.iter().map(|f| Source::File(f.clone())).collect(), Source::Default),
                    Some(p) => (vec![Source::File(p.target.clone())], Source::Default),
                    None => return self.list(),
                },
            };

            let server = match &target {
                Target::Server { id, .. } => ssh::run(id, "echo", &["portix-connected".to_owned()]).map(|_| "Connected over SSH".to_owned()),
                Target::Local => Ok("This computer".to_owned()),
                Target::Saved(_) => Ok(self.saved_profile().map_or("Saved", |p| p.kind.label()).to_owned()),
            };
            let ok = server.is_ok();
            done.push(step("Server", server));
            if !ok {
                return fail(self, done);
            }

            let client = kubectl(&client, &["version", "--client", "-o", "json"]).map(|j| sources::version_of(&j, "clientVersion").map_or("Found".to_owned(), |v| format!("kubectl {v}")));
            let ok = client.is_ok();
            done.push(step("kubectl", client.map_err(|e| format!("kubectl did not run: {e}"))));
            if !ok {
                return fail(self, done);
            }

            let mut contexts = Vec::new();
            let mut error = None;
            for source in &sources {
                match contexts_of(source) {
                    Ok(c) => contexts.extend(c),
                    Err(e) => error = Some(e),
                }
            }
            let cluster = match contexts.first() {
                None => Err(error.unwrap_or_else(|| "kubectl has no contexts here.".into())),
                Some(c) => kubectl(&c.source, &["--context", &c.name, "version", "-o", "json", "--request-timeout=10s"])
                    .map(|j| format!("{} · {}", c.name, sources::version_of(&j, "serverVersion").unwrap_or_else(|| "answered".into()))),
            };
            let ok = cluster.is_ok();
            done.push(step("Cluster", cluster));
            if !ok {
                return fail(self, done);
            }

            self.contexts = contexts;
            self.context = self.contexts.first().map(|c| c.name.clone());
            self.namespace = Some("default".into());
            self.load_namespaces();
            self.load_pods();
            self.add_tab();
        }

        fn load_namespaces(&mut self) {
            // Some users may list pods in a namespace but not list namespaces: keep the one we have.
            let (source, ctx) = (self.source(), self.context());
            self.namespaces = kubectl(&source, &["--context", &ctx, "get", "namespaces", "-o", "json"])
                .and_then(|b| pods::parse_namespaces(&b))
                .unwrap_or_else(|_| self.namespace.iter().cloned().collect());
        }

        fn ns(&self) -> String {
            self.namespace.clone().unwrap_or_else(|| "default".into())
        }

        fn load_pods(&mut self) {
            let (source, ctx, ns) = (self.source(), self.context(), self.ns());
            match kubectl(&source, &["--context", &ctx, "--namespace", &ns, "get", "pods", "-o", "json"]).and_then(|b| pods::parse_pods(&b)) {
                Ok(p) => self.pods = p,
                Err(e) => {
                    self.pods.clear();
                    self.notice = Some(e);
                }
            }
        }

        fn tab(&self) -> Option<&LogTab> {
            self.tabs.get(self.active)
        }

        fn tab_mut(&mut self) -> Option<&mut LogTab> {
            self.tabs.get_mut(self.active)
        }

        /// A new tab with every pod of the namespace at the left.
        fn add_tab(&mut self) {
            self.next_tab += 1;
            self.tabs.push(LogTab::new(self.next_tab, self.ns()));
            self.active = self.tabs.len() - 1;
            self.load_logs();
        }

        fn select_tab(&mut self, id: &str) {
            let Some(ix) = self.tabs.iter().position(|t| t.id.to_string() == id) else { return };
            self.active = ix;
            // The list at the left follows the tab's namespace.
            let ns = self.tabs[ix].namespace.clone();
            if self.namespace.as_deref() != Some(ns.as_str()) {
                self.namespace = Some(ns);
                self.load_pods();
            }
        }

        fn close_tab(&mut self, id: &str) {
            let Some(ix) = self.tabs.iter().position(|t| t.id.to_string() == id) else { return };
            self.tabs.remove(ix);
            if self.tabs.is_empty() {
                return self.add_tab();
            }
            if self.active >= ix && self.active > 0 {
                self.active -= 1;
            }
            let id = self.tabs[self.active].id.to_string();
            self.select_tab(&id);
        }

        /// The tab shows every pod of the namespace at the left.
        fn show_all(&mut self) {
            let ns = self.ns();
            let Some(t) = self.tab_mut() else { return };
            t.namespace = ns;
            t.pod = None;
            t.container = None;
            self.load_logs();
        }

        fn open_pod(&mut self, pod: &str) {
            let (ns, container) = (self.ns(), self.pods.iter().find(|p| p.name == pod).and_then(|p| p.containers.first().cloned()));
            let Some(t) = self.tab_mut() else { return };
            t.namespace = ns;
            t.pod = Some(pod.to_owned());
            t.container = container;
            self.load_logs();
        }

        /// kubectl logs for a tab, with `window`, in time order.
        fn logs_since(&self, tab: &LogTab, window: &[String]) -> Result<String, String> {
            let (source, ctx) = (self.source(), self.context());
            let mut args = vec!["--context", &ctx, "--namespace", &tab.namespace, "logs"];
            match &tab.pod {
                Some(pod) => {
                    let Some(container) = &tab.container else { return Err("This pod has no container.".into()) };
                    args.extend([pod.as_str(), "--container", container, "--timestamps"]);
                }
                None => args.extend(logs::ALL_PODS_ARGS),
            }
            args.extend(window.iter().map(String::as_str));
            kubectl(&source, &args).map(|t| logs::sorted(&t))
        }

        /// The tab's log again, from the time chosen.
        fn load_logs(&mut self) {
            let Some(tab) = self.tab() else { return };
            let loaded = if tab.window == logs::FROM && tab.from.is_none() {
                None
            } else {
                let window = logs::window_args(&tab.window, tab.from.as_deref());
                Some(self.logs_since(tab, &window).map(|text| {
                    let mut lines = Vec::new();
                    logs::merge(&mut lines, &text);
                    lines
                }))
            };
            if let Some(t) = self.tab_mut() {
                t.logs = loaded;
            }
        }

        /// A live log's tick: the lines since the newest one shown.
        fn follow(&mut self) {
            let Some(tab) = self.tab() else { return };
            let Some(Ok(lines)) = &tab.logs else { return };
            let window: Vec<String> = match logs::last_time(lines) {
                Some(t) => vec!["--since-time".into(), t.into(), "--tail".into(), logs::LINES_ARG.into()],
                None => vec!["--since".into(), "5s".into(), "--tail".into(), logs::LINES_ARG.into()],
            };
            let got = self.logs_since(tab, &window);
            let Some(t) = self.tab_mut() else { return };
            match got {
                Ok(text) => {
                    if let Some(Ok(lines)) = &mut t.logs {
                        logs::merge(lines, &text);
                    }
                }
                // The pod went away or the cluster stopped answering: stop following and say why.
                Err(e) => {
                    t.live = false;
                    self.notice = Some(format!("Live log stopped: {e}"));
                }
            }
        }

        /// Saves a new connection once kubectl lists its contexts, then connects to it.
        fn save_new(&mut self, form: &str) {
            let Some(kind) = self.form.as_ref().map(|f| f.kind) else { return };
            let name = match profiles::check_name(&field(form, "name"), &self.profiles) {
                Ok(n) => n,
                Err(e) => return self.notice = Some(e),
            };
            let profile = match kind {
                Kind::File => {
                    let Some(path) = self.form.as_ref().and_then(|f| f.file.clone()) else { return self.notice = Some("Choose the kubeconfig file first.".into()) };
                    Profile { name, kind, target: path, ..Profile::default() }
                }
                Kind::Rancher => match rancher_login(&name, &field(form, "url"), &field(form, "user"), &password(form)) {
                    Ok(p) => p,
                    Err(e) => return self.notice = Some(e),
                },
            };
            if kind == Kind::File {
                match contexts_of(&Source::File(profile.target.clone())) {
                    Ok(c) if c.is_empty() => return self.notice = Some("kubectl found no contexts in this file.".into()),
                    Ok(_) => {}
                    Err(e) => return self.notice = Some(format!("kubectl could not read this file: {e}")),
                }
            }
            let mut all = self.profiles.clone();
            all.push(profile);
            if let Err(e) = save(&all) {
                return self.notice = Some(format!("Could not save the connection: {e}"));
            }
            self.profiles = all;
            let name = self.profiles.last().map(|p| p.name.clone()).unwrap_or_default();
            self.notice = Some(format!("Saved {name}."));
            self.connect(Target::Saved(name));
        }

        /// The Rancher password typed again: a new token.
        fn relogin(&mut self, form: &str) {
            let Some(old) = self.saved_profile().cloned() else { return };
            match rancher_login(&old.name, &old.target, &old.user, &password(form)) {
                Ok(new) => {
                    let all: Vec<Profile> = self.profiles.iter().map(|p| if p.name == old.name { new.clone() } else { p.clone() }).collect();
                    if let Err(e) = save(&all) {
                        return self.notice = Some(format!("Could not save the login: {e}"));
                    }
                    self.profiles = all;
                    self.notice = Some("Logged in again.".into());
                    self.connect(Target::Saved(old.name));
                }
                Err(e) => self.notice = Some(e),
            }
        }

        /// Forgets the saved connection open; a Rancher login's token files are deleted.
        fn remove(&mut self) {
            let Some(gone) = self.saved_profile().cloned() else { return };
            let all: Vec<Profile> = self.profiles.iter().filter(|p| p.name != gone.name).cloned().collect();
            if let Err(e) = save(&all) {
                return self.notice = Some(format!("Could not remove {}: {e}", gone.name));
            }
            rancher_logout(&gone);
            for f in &gone.files {
                let _ = private_files::remove(files::short(f));
            }
            self.list();
            self.notice = Some(match gone.kind {
                Kind::File => format!("Removed {}. The kubeconfig file itself is untouched.", gone.name),
                Kind::Rancher => format!("Removed {}; it is logged out of Rancher and its token is deleted from this computer.", gone.name),
            });
        }

        fn notice(&self, parts: &mut Vec<Node>) {
            if let Some(n) = &self.notice {
                // Done messages read quietly; anything else is why something failed.
                let done = ["Saved ", "Removed ", "Logged in again"].iter().any(|d| n.starts_with(d));
                parts.push(Node::text(n.clone(), if done { TextStyle::Muted } else { TextStyle::Error }));
            }
        }

        /// The servers to pick from, like Portix's SSH profiles.
        fn pick(&self) -> Node {
            let mut parts = Vec::new();
            self.notice(&mut parts);
            if let Some(form) = &self.form {
                parts.extend(self.form(form));
                return Node::column(parts);
            }
            parts.push(Node::row(vec![Node::text("Kubernetes", TextStyle::Title), Node::Button { id: "new".into(), label: "New connection".into(), primary: false }]));
            let mut cards = vec![Card { id: "local".into(), title: profiles::LOCAL.into(), subtitle: "Your kubeconfig".into(), badge: "Local".into() }];
            cards.extend(self.servers.iter().map(|(id, name, group)| Card { id: format!("ssh:{id}"), title: name.clone(), subtitle: group.clone(), badge: "SSH".into() }));
            cards.extend(self.profiles.iter().map(|p| Card {
                id: format!("conn:{}", p.name),
                title: p.name.clone(),
                subtitle: String::new(),
                badge: match p.kind {
                    Kind::File => "Kubeconfig".into(),
                    Kind::Rancher => "Rancher".into(),
                },
            }));
            parts.push(Node::Cards { id: "servers".into(), cards, search: Some("Search servers".into()) });
            if self.servers.is_empty() {
                parts.push(Node::text("To use kubectl on a server, open its SSH profile, then Advanced, and tick “Kubernetes may run its commands here”.", TextStyle::Muted));
            }
            Node::column(parts)
        }

        /// A connection that failed: how far it got, and what to do.
        fn failed(&self, steps: &[Step]) -> Node {
            let name = self.target.as_ref().map(Target::name).unwrap_or_default();
            let mut parts = Vec::new();
            self.notice(&mut parts);
            parts.push(Node::text(format!("Connecting to {name}"), TextStyle::Title));
            parts.push(Node::Steps { steps: steps.to_vec() });
            let why = steps.iter().find(|s| s.state == StepState::Failed).map(|s| s.detail.clone()).unwrap_or_default();
            if self.saved_profile().is_some_and(|p| p.kind == Kind::Rancher) && sources::expired(&why) {
                parts.push(Node::Empty { title: "The Rancher login has expired".into(), text: "Type the password again to get a new token.".into() });
                parts.push(Node::Form { id: "relogin".into(), fields: vec![Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true }], submit: "Log in again".into() });
            }
            let mut buttons = vec![Node::Button { id: "retry".into(), label: "Try again".into(), primary: true }, Node::Button { id: "back".into(), label: "Back to servers".into(), primary: false }];
            if self.saved_profile().is_some() {
                buttons.push(Node::Button { id: "remove".into(), label: "Remove connection".into(), primary: false });
            }
            parts.push(Node::row(buttons));
            Node::column(parts)
        }

        /// The column at the left: back, the context and namespace, the pods.
        fn side(&self, now: i64) -> Vec<Node> {
            let name = self.target.as_ref().map(Target::name).unwrap_or_default();
            let mut parts = vec![
                Node::row(vec![Node::Button { id: "back".into(), label: "← Servers".into(), primary: false }, Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false }]),
                Node::text(name, TextStyle::Title),
                Node::Select { id: "context".into(), label: "Context".into(), options: self.contexts.iter().map(|c| c.name.clone()).collect(), selected: self.context.clone() },
                Node::Select { id: "namespace".into(), label: "Namespace".into(), options: self.namespaces.clone(), selected: self.namespace.clone() },
            ];
            let all = self.tab().is_some_and(|t| t.pod.is_none() && Some(&t.namespace) == self.namespace.as_ref());
            parts.push(Node::Button { id: "all".into(), label: "Logs of all pods".into(), primary: !all });
            if self.pods.is_empty() {
                parts.push(Node::text(format!("No pods in {}.", self.namespace.as_deref().unwrap_or("this namespace")), TextStyle::Muted));
            } else {
                parts.push(Node::Table {
                    id: "pods".into(),
                    columns: vec![format!("Pods ({})", self.pods.len()), "Status".into()],
                    rows: self
                        .pods
                        .iter()
                        .map(|p| {
                            let row = p.row(now);
                            Row { cells: row.cells.into_iter().take(2).collect(), ..row }
                        })
                        .collect(),
                    selected: self.tab().filter(|t| Some(&t.namespace) == self.namespace.as_ref()).and_then(|t| t.pod.clone()),
                    search: Some("Search pods".into()),
                });
            }
            if self.saved_profile().is_some() {
                parts.push(Node::Button { id: "remove".into(), label: "Remove connection".into(), primary: false });
            }
            parts
        }

        /// The new-connection form: a kubeconfig file or a Rancher login.
        fn form(&self, form: &NewForm) -> Vec<Node> {
            let name = Field { name: "name".into(), label: "Name".into(), placeholder: "prod".into(), secret: false };
            let mut parts = vec![
                Node::text("New connection", TextStyle::Title),
                Node::text("For a server, use its SSH profile instead: it is listed with the others once you allow Kubernetes in the profile.", TextStyle::Muted),
                Node::Select { id: "kind".into(), label: "Type".into(), options: Kind::ALL.iter().map(|k| k.label().to_string()).collect(), selected: Some(form.kind.label().into()) },
            ];
            match form.kind {
                Kind::File => {
                    parts.push(Node::text("A kubeconfig file on this computer. Portix keeps where it is, not a copy.", TextStyle::Muted));
                    parts.push(Node::row(vec![
                        Node::File { id: "pick-file".into(), label: "Choose file…".into() },
                        Node::text(form.file.as_deref().map_or("No file chosen".to_owned(), |f| files::short(f).to_owned()), TextStyle::Mono),
                    ]));
                    parts.push(Node::Form { id: "new-file".into(), fields: vec![name], submit: "Save".into() });
                }
                Kind::Rancher => {
                    parts.push(Node::text("A local Rancher user. The password is sent to Rancher once and not kept; the token Rancher returns is kept on this computer, readable by you only, until you remove the connection.", TextStyle::Muted));
                    parts.push(Node::Form {
                        id: "new-rancher".into(),
                        fields: vec![
                            name,
                            Field { name: "url".into(), label: "Rancher address".into(), placeholder: "https://rancher.example.com".into(), secret: false },
                            Field { name: "user".into(), label: "Username".into(), placeholder: String::new(), secret: false },
                            Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true },
                        ],
                        submit: "Save".into(),
                    });
                }
            }
            parts.push(Node::Button { id: "cancel".into(), label: "Cancel".into(), primary: false });
            parts
        }

        /// The right side: the log tabs, and the open one's log.
        fn main(&self, now: i64) -> Vec<Node> {
            let mut parts = Vec::new();
            self.notice(&mut parts);
            let Some(tab) = self.tab() else { return parts };
            parts.push(Node::Tabs {
                id: "tabs".into(),
                tabs: self.tabs.iter().map(|t| Tab { id: t.id.to_string(), label: t.label() }).collect(),
                selected: Some(tab.id.to_string()),
                closable: true,
                add: Some("New tab".into()),
            });
            let pod = tab.pod.as_ref().and_then(|n| self.pods.iter().find(|p| &p.name == n && Some(&tab.namespace) == self.namespace.as_ref()));
            match (&tab.pod, pod) {
                (Some(name), Some(pod)) => {
                    let age = pod.row(now).cells.get(4).cloned().unwrap_or_default();
                    let status = match pod.severity() {
                        Status::Ok => TextStyle::Muted,
                        _ => TextStyle::Error,
                    };
                    parts.push(Node::text(name.clone(), TextStyle::Title));
                    parts.push(Node::text(format!("{} · ready {} · {} restarts · {age} old · {}", pod.status, pod.ready, pod.restarts, tab.namespace), status));
                }
                (Some(name), None) => parts.push(Node::text(format!("{name} · {}", tab.namespace), TextStyle::Title)),
                (None, _) => parts.push(Node::text(format!("All pods in {}", tab.namespace), TextStyle::Title)),
            }
            let mut controls = Vec::new();
            if let Some(pod) = pod {
                controls.push(Node::Select { id: "container".into(), label: "Container".into(), options: pod.containers.clone(), selected: tab.container.clone() });
            }
            controls.push(Node::Select { id: "window".into(), label: "Time (UTC)".into(), options: logs::WINDOWS.iter().map(|w| w.to_string()).collect(), selected: Some(tab.window.clone()) });
            controls.push(Node::Button { id: "live".into(), label: if tab.live { "Live: on".into() } else { "Live: off".into() }, primary: tab.live });
            parts.push(Node::row(controls));
            if tab.window == logs::FROM {
                parts.push(Node::Form {
                    id: "from".into(),
                    fields: vec![Field { name: "time".into(), label: "From (UTC)".into(), placeholder: tab.from.clone().unwrap_or_else(|| "2026-12-04 09:30".into()), secret: false }],
                    submit: "Show".into(),
                });
            }
            parts.push(match &tab.logs {
                None => Node::text("Type a time to show the log from.", TextStyle::Muted),
                Some(Ok(lines)) if lines.is_empty() && !tab.live => Node::Empty { title: "No log lines".into(), text: "Nothing was written in this time. Pick a longer time, or turn Live on to wait for new lines.".into() },
                Some(Ok(lines)) => Node::Log { text: logs::shown(lines), follow: tab.live.then(|| "tick".into()) },
                Some(Err(e)) => Node::text(e.clone(), TextStyle::Error),
            });
            parts
        }

        fn view(&self) -> Node {
            if self.target.is_none() {
                return self.pick();
            }
            if let Some(steps) = &self.steps {
                return self.failed(steps);
            }
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            Node::Split { side: self.side(now), main: self.main(now) }
        }
    }

    /// Logs in to Rancher with a local user's name and password: Rancher
    /// returns a token, which then lists the clusters it allows, and a
    /// private kubeconfig is written for each. The password is only in a
    /// private file while kubectl sends it, never in a command line.
    fn rancher_login(name: &str, url: &str, user: &str, password: &str) -> Result<Profile, String> {
        let url = sources::rancher_url(url)?;
        if user.is_empty() || password.is_empty() {
            return Err("Type the Rancher username and password.".into());
        }
        let keep = |e: String| format!("Could not keep the login: {e}");
        let anon = private_files::write("rancher-login.yaml", &sources::kubeconfig(&url, "rancher", "")).map_err(keep)?;
        let body = private_files::write("rancher-login.json", &sources::login_body(user, password)).map_err(keep);
        let answer = body.and_then(|body| kubectl(&Source::File(anon), &["create", "--raw", sources::LOGIN_PATH, "-f", &body]).map_err(|e| sources::login_error(&e)));
        let _ = private_files::remove("rancher-login.json");
        let _ = private_files::remove("rancher-login.yaml");
        let token = sources::login_token(&answer?)?;
        let api = private_files::write("rancher-api.yaml", &sources::kubeconfig(&url, "rancher", &token)).map_err(keep)?;
        let answer = kubectl(&Source::File(api), &["get", "--raw", "/v3/clusters"]);
        let _ = private_files::remove("rancher-api.yaml");
        let clusters = answer.and_then(|j| sources::parse_clusters(&j)).map_err(|e| format!("Rancher did not list the clusters: {e}"))?;
        if clusters.is_empty() {
            return Err("This user sees no clusters in Rancher.".into());
        }
        let mut written = Vec::new();
        for c in &clusters {
            let server = format!("{url}/k8s/clusters/{}", c.id);
            let file = sources::file_name(&format!("{name}-{}", c.id));
            written.push(private_files::write(&file, &sources::kubeconfig(&server, &c.name, &token)).map_err(keep)?);
        }
        Ok(Profile { name: name.to_owned(), kind: Kind::Rancher, target: url, files: written, user: user.to_owned() })
    }

    /// Ends a Rancher login's token on the server, before its files go.
    fn rancher_logout(profile: &Profile) {
        let Some(file) = profile.files.first() else { return };
        if let Ok(empty) = private_files::write("rancher-logout.json", "{}") {
            let _ = kubectl(&Source::File(file.clone()), &["create", "--raw", sources::LOGOUT_PATH, "-f", &empty]);
            let _ = private_files::remove("rancher-logout.json");
        }
    }

    /// A form's password field, exactly as typed: spaces count.
    fn password(form: &str) -> String {
        serde_json::from_str::<serde_json::Value>(form).ok().and_then(|v| v.get("password")?.as_str().map(str::to_owned)).unwrap_or_default()
    }

    /// One field of a sent form (a JSON object of strings).
    fn field(form: &str, name: &str) -> String {
        serde_json::from_str::<serde_json::Value>(form).ok().and_then(|v| v.get(name)?.as_str().map(|s| s.trim().to_owned())).unwrap_or_default()
    }

    struct Kubernetes;

    impl Guest for Kubernetes {
        fn render(_view: String) -> String {
            STATE.with_borrow_mut(|s| {
                if !s.loaded {
                    s.list();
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
                    "servers" => match s.target_of(&value) {
                        Some(t) => s.connect(t),
                        None => s.list(),
                    },
                    "back" => s.list(),
                    "retry" | "refresh" => {
                        if let Some(t) = s.target.clone() {
                            s.connect(t);
                        }
                    }
                    "new" => s.form = Some(NewForm { kind: Kind::File, file: None }),
                    "cancel" => s.form = None,
                    "kind" => {
                        if let (Some(f), Some(k)) = (&mut s.form, Kind::from_label(&value)) {
                            f.kind = k;
                        }
                    }
                    "pick-file" => {
                        if let Some(f) = &mut s.form {
                            f.file = files::usable(&value).then_some(value);
                        }
                    }
                    "new-file" | "new-rancher" => s.save_new(&value),
                    "remove" => s.remove(),
                    "relogin" => s.relogin(&value),
                    "context" => {
                        s.namespace = Some("default".into());
                        s.context = Some(value);
                        s.load_namespaces();
                        s.load_pods();
                        s.tabs.clear();
                        s.add_tab();
                    }
                    // A namespace shows its pods, and the tab their logs.
                    "namespace" => {
                        s.namespace = Some(value);
                        s.load_pods();
                        s.show_all();
                    }
                    "all" => s.show_all(),
                    "pods" => s.open_pod(&value),
                    "tabs" => s.select_tab(&value),
                    "tabs-close" => s.close_tab(&value),
                    "tabs-add" => s.add_tab(),
                    "container" => {
                        if let Some(t) = s.tab_mut() {
                            t.container = Some(value);
                        }
                        s.load_logs();
                    }
                    "window" => {
                        if let Some(t) = s.tab_mut() {
                            t.window = value;
                        }
                        s.load_logs();
                    }
                    "from" => match logs::parse_from(&field(&value, "time")) {
                        Ok(time) => {
                            if let Some(t) = s.tab_mut() {
                                t.from = Some(time);
                            }
                            s.load_logs();
                        }
                        Err(e) => s.notice = Some(e),
                    },
                    "live" => {
                        if let Some(t) = s.tab_mut() {
                            t.live = !t.live;
                        }
                    }
                    "tick" if s.tab().is_some_and(|t| t.live) => s.follow(),
                    _ => {}
                }
            })
        }
    }

    export_extension!(Kubernetes);
}
