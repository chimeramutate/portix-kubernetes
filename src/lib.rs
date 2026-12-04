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

    use portix_extension::guest::portix::extension::ssh::Server;
    use portix_extension::guest::portix::extension::{files as private_files, process, secrets, ssh, storage};
    use portix_extension::guest::{Guest, export_extension};
    use portix_extension::ui::{Field, Node, Row, Status, TextStyle};

    use crate::pods::{self, Pod};
    use crate::profiles::{self, Kind, Profile};
    use crate::{files, logs, sources};

    /// Where a context lives, and so how kubectl is run for it.
    #[derive(Clone)]
    enum Source {
        /// `~/.kube/config` (or $KUBECONFIG) on this computer.
        Default,
        /// A kubeconfig file: `kubectl --kubeconfig <file>`, also the ones a Rancher login wrote.
        File(String),
        /// kubectl on a server, over Portix's SSH.
        Ssh(Server),
    }

    /// Runs kubectl for `source`; its output, or what went wrong.
    fn kubectl(source: &Source, args: &[&str]) -> Result<String, String> {
        let (command, all): (&str, Vec<String>) = match source {
            Source::Default => ("kubectl", args.iter().map(|a| a.to_string()).collect()),
            Source::File(f) => ("kubectl", ["--kubeconfig", f.as_str()].iter().chain(args).map(|a| a.to_string()).collect()),
            // Portix quotes each argument for the server's shell.
            Source::Ssh(server) => return ssh::run(server, "kubectl", &args.iter().map(|a| a.to_string()).collect::<Vec<_>>()),
        };
        let out = process::run(command, &all)?;
        if out.status == 0 { Ok(out.stdout) } else { Err(crate::short_error(&out.stderr)) }
    }

    /// Where a connection's contexts come from.
    fn sources_of(profile: &Profile) -> Vec<Source> {
        match profile.kind {
            Kind::File => vec![Source::File(profile.target.clone())],
            Kind::Ssh => vec![Source::Ssh(Server {
                host: profile.target.clone(),
                port: if profile.port == 0 { 22 } else { profile.port },
                user: profile.user.clone(),
                password_secret: (!profile.secret.is_empty()).then(|| profile.secret.clone()),
                key_file: (!profile.key.is_empty()).then(|| profile.key.clone()),
            })],
            Kind::Rancher => profile.files.iter().map(|f| Source::File(f.clone())).collect(),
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
        profiles: Vec<Profile>,
        /// The connection on screen, by name.
        profile: Option<String>,
        form: Option<NewForm>,
        contexts: Vec<Context>,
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
        /// About the last thing done, shown above the rest.
        notice: Option<String>,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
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

        fn first_load(&mut self) {
            self.loaded = true;
            self.window = logs::WINDOWS[0].into();
            self.profiles = saved();
            let first = if self.profiles.is_empty() { profiles::LOCAL.to_owned() } else { self.profiles[0].name.clone() };
            self.open_profile(&first);
        }

        /// Shows a connection: its contexts, then the pods of the first one.
        fn open_profile(&mut self, name: &str) {
            self.form = None;
            self.profile = Some(name.to_owned());
            self.contexts.clear();
            self.context = None;
            self.namespaces.clear();
            self.pods.clear();
            self.pod = None;
            self.logs = None;
            self.live = false;
            self.error = None;
            let sources = match self.profiles.iter().find(|p| p.name == name) {
                Some(p) => sources_of(p),
                None => vec![Source::Default],
            };
            for source in sources {
                match contexts_of(&source) {
                    Ok(c) => self.contexts.extend(c),
                    Err(e) => self.error = Some(e),
                }
            }
            if self.contexts.is_empty() {
                self.error.get_or_insert_with(|| "This connection has no contexts.".into());
                return;
            }
            self.error = None;
            self.context = self.contexts.first().map(|c| c.name.clone());
            self.namespace = Some("default".into());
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

        /// Saves a new connection once it answers: kubectl must list its contexts.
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
                Kind::Ssh => {
                    let (host, user) = (field(form, "host"), field(form, "user"));
                    let plain = |s: &str| !s.is_empty() && !s.starts_with('-') && !s.contains(char::is_whitespace);
                    if !plain(&host) || !plain(&user) {
                        return self.notice = Some("Type the server's address and user name. Neither can start with - or hold spaces.".into());
                    }
                    let port = match profiles::port(&field(form, "port")) {
                        Ok(p) => p,
                        Err(e) => return self.notice = Some(e),
                    };
                    let key = self.form.as_ref().and_then(|f| f.file.clone()).unwrap_or_default();
                    let password = password(form);
                    if password.is_empty() && key.is_empty() {
                        return self.notice = Some("Type the password, or choose a key file.".into());
                    }
                    let secret = if password.is_empty() { String::new() } else { profiles::secret_name(&name) };
                    if !secret.is_empty() {
                        if let Err(e) = secrets::set(&secret, &password) {
                            return self.notice = Some(format!("Could not keep the password: {e}"));
                        }
                    }
                    Profile { name, kind, target: host, user, port, key, secret, ..Profile::default() }
                }
                Kind::Rancher => match rancher_login(&name, &field(form, "url"), &field(form, "user"), &password(form)) {
                    Ok(p) => p,
                    Err(e) => return self.notice = Some(e),
                },
            };
            let found: Result<usize, String> = sources_of(&profile).iter().try_fold(0, |n, s| contexts_of(s).map(|c| n + c.len()));
            let failed = match found {
                Ok(0) => Some("kubectl found no contexts there.".to_owned()),
                Ok(_) => None,
                Err(e) => Some(format!("Could not connect: {e}")),
            };
            if let Some(e) = failed {
                // Nothing of a connection that is not saved stays behind.
                if !profile.secret.is_empty() {
                    let _ = secrets::remove(&profile.secret);
                }
                return self.notice = Some(e);
            }
            let mut all = self.profiles.clone();
            all.push(profile);
            if let Err(e) = save(&all) {
                return self.notice = Some(format!("Could not save the connection: {e}"));
            }
            self.profiles = all;
            let name = self.profiles.last().map(|p| p.name.clone()).unwrap_or_default();
            self.notice = Some(format!("Saved {name}."));
            self.open_profile(&name);
        }

        /// The password typed again: a new Rancher token, or the SSH password replaced.
        fn relogin(&mut self, form: &str) {
            let Some(old) = self.profile.as_ref().and_then(|n| self.profiles.iter().find(|p| &p.name == n)).cloned() else { return };
            if old.kind == Kind::Ssh {
                let secret = profiles::secret_name(&old.name);
                if let Err(e) = secrets::set(&secret, &password(form)) {
                    return self.notice = Some(format!("Could not keep the password: {e}"));
                }
                if old.secret != secret {
                    let all: Vec<Profile> = self.profiles.iter().map(|p| if p.name == old.name { Profile { secret: secret.clone(), ..p.clone() } } else { p.clone() }).collect();
                    if let Err(e) = save(&all) {
                        return self.notice = Some(format!("Could not save the password: {e}"));
                    }
                    self.profiles = all;
                }
                return self.open_profile(&old.name);
            }
            match rancher_login(&old.name, &old.target, &old.user, &password(form)) {
                Ok(new) => {
                    let all: Vec<Profile> = self.profiles.iter().map(|p| if p.name == old.name { new.clone() } else { p.clone() }).collect();
                    if let Err(e) = save(&all) {
                        return self.notice = Some(format!("Could not save the login: {e}"));
                    }
                    self.profiles = all;
                    self.notice = Some("Logged in again.".into());
                    self.open_profile(&old.name);
                }
                Err(e) => self.notice = Some(e),
            }
        }

        /// Forgets the connection on screen; a Rancher login's token files are deleted.
        fn remove(&mut self) {
            let Some(name) = self.profile.clone() else { return };
            let Some(gone) = self.profiles.iter().find(|p| p.name == name).cloned() else { return };
            let all: Vec<Profile> = self.profiles.iter().filter(|p| p.name != name).cloned().collect();
            if let Err(e) = save(&all) {
                return self.notice = Some(format!("Could not remove {name}: {e}"));
            }
            rancher_logout(&gone);
            if !gone.secret.is_empty() {
                let _ = secrets::remove(&gone.secret);
            }
            for f in &gone.files {
                let _ = private_files::remove(files::short(f));
            }
            self.profiles = all;
            self.notice = Some(match gone.kind {
                Kind::File => format!("Removed {name}. The kubeconfig file itself is untouched."),
                Kind::Rancher => format!("Removed {name}; it is logged out of Rancher and its token is deleted from this computer."),
                Kind::Ssh => format!("Removed {name}."),
            });
            let next = self.profiles.first().map_or(profiles::LOCAL.to_owned(), |p| p.name.clone());
            self.open_profile(&next);
        }

        /// The list at the left: the connections, then the pods of the one open.
        fn side(&self, now: i64) -> Vec<Node> {
            let mut rows = vec![Row { id: profiles::LOCAL.into(), cells: vec![profiles::LOCAL.into(), "kubeconfig".into()], status: None }];
            rows.extend(self.profiles.iter().map(|p| Row { id: p.name.clone(), cells: vec![p.name.clone(), p.kind.label().into()], status: None }));
            let mut parts = vec![
                Node::Table { id: "connections".into(), columns: vec!["Connections".into(), "Type".into()], rows, selected: if self.form.is_some() { None } else { self.profile.clone() }, search: None },
                Node::Button { id: "new".into(), label: "New connection".into(), primary: self.form.is_none() },
            ];
            if self.form.is_some() || self.error.is_some() {
                return parts;
            }
            parts.push(Node::row(vec![
                Node::Select { id: "context".into(), label: "Context".into(), options: self.contexts.iter().map(|c| c.name.clone()).collect(), selected: self.context.clone() },
                Node::Select { id: "namespace".into(), label: "Namespace".into(), options: self.namespaces.clone(), selected: self.namespace.clone() },
            ]));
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
                    selected: self.pod.clone(),
                    search: Some("Search pods".into()),
                });
            }
            parts
        }

        /// The new-connection form.
        fn form(&self, form: &NewForm) -> Vec<Node> {
            let name = Field { name: "name".into(), label: "Name".into(), placeholder: "prod".into(), secret: false };
            let mut parts = vec![
                Node::text("New connection", TextStyle::Title),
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
                Kind::Ssh => {
                    parts.push(Node::text("Runs kubectl on the server over Portix's SSH. The password goes in the system keychain; or choose a key file instead.", TextStyle::Muted));
                    parts.push(Node::row(vec![
                        Node::File { id: "pick-file".into(), label: "Key file…".into() },
                        Node::text(form.file.as_deref().map_or("No key file: password login".to_owned(), |f| files::short(f).to_owned()), TextStyle::Mono),
                    ]));
                    parts.push(Node::Form {
                        id: "new-ssh".into(),
                        fields: vec![
                            name,
                            Field { name: "host".into(), label: "Server address".into(), placeholder: "10.0.0.5".into(), secret: false },
                            Field { name: "port".into(), label: "Port".into(), placeholder: "22".into(), secret: false },
                            Field { name: "user".into(), label: "User".into(), placeholder: "root".into(), secret: false },
                            Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true },
                        ],
                        submit: "Save".into(),
                    });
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

        /// The right side: the form, why the connection failed, or the pod's log.
        fn main(&self, now: i64) -> Vec<Node> {
            let mut parts = Vec::new();
            if let Some(n) = &self.notice {
                // Done messages read quietly; anything else is why something failed.
                let done = ["Saved ", "Removed ", "Logged in again"].iter().any(|d| n.starts_with(d));
                parts.push(Node::text(n.clone(), if done { TextStyle::Muted } else { TextStyle::Error }));
            }
            if let Some(form) = &self.form {
                parts.extend(self.form(form));
                return parts;
            }
            let name = self.profile.clone().unwrap_or_default();
            let removable = self.profiles.iter().any(|p| p.name == name);
            let mut head = vec![Node::text(name.clone(), TextStyle::Title), Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false }];
            if removable {
                head.push(Node::Button { id: "remove".into(), label: "Remove connection".into(), primary: false });
            }
            parts.push(Node::row(head));
            if let Some(e) = &self.error {
                let kind = self.profiles.iter().find(|p| p.name == name).map(|p| p.kind);
                if kind == Some(Kind::Ssh) {
                    parts.push(Node::Empty { title: format!("Cannot connect to {name}"), text: format!("{e} If the password changed, type the new one.") });
                    parts.push(Node::Form { id: "relogin".into(), fields: vec![Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true }], submit: "Save password".into() });
                } else if kind == Some(Kind::Rancher) && sources::expired(e) {
                    parts.push(Node::Empty { title: "The Rancher login has expired".into(), text: "Type the password again to get a new token.".into() });
                    parts.push(Node::Form { id: "relogin".into(), fields: vec![Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true }], submit: "Log in again".into() });
                } else {
                    parts.push(Node::Empty { title: format!("Cannot connect to {name}"), text: format!("{e} Check the connection, then Refresh.") });
                }
                return parts;
            }
            let Some(pod) = self.pod.as_ref().and_then(|n| self.pods.iter().find(|p| &p.name == n)) else {
                parts.push(Node::Empty { title: "Pick a pod".into(), text: "Its log shows here. Search the list at the left to find one.".into() });
                return parts;
            };
            let age = pod.row(now).cells.get(4).cloned().unwrap_or_default();
            let status = match pod.severity() {
                Status::Ok => TextStyle::Muted,
                _ => TextStyle::Error,
            };
            parts.push(Node::text(pod.name.clone(), TextStyle::Mono));
            parts.push(Node::text(format!("{} · ready {} · {} restarts · {age} old", pod.status, pod.ready, pod.restarts), status));
            parts.push(Node::row(vec![
                Node::Select { id: "container".into(), label: "Container".into(), options: pod.containers.clone(), selected: self.container.clone() },
                Node::Select { id: "window".into(), label: "Time (UTC)".into(), options: logs::WINDOWS.iter().map(|w| w.to_string()).collect(), selected: Some(self.window.clone()) },
                Node::Button { id: "live".into(), label: if self.live { "Live: on".into() } else { "Live: off".into() }, primary: self.live },
            ]));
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
        Ok(Profile { name: name.to_owned(), kind: Kind::Rancher, target: url, files: written, user: user.to_owned(), ..Profile::default() })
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
                    s.first_load();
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
                    "connections" => s.open_profile(&value),
                    "new" => s.form = Some(NewForm { kind: Kind::File, file: None }),
                    "cancel" => s.form = None,
                    "kind" => {
                        if let (Some(f), Some(k)) = (&mut s.form, Kind::from_label(&value)) {
                            // A kubeconfig file is not a key file.
                            if f.kind != k {
                                f.file = None;
                            }
                            f.kind = k;
                        }
                    }
                    "pick-file" => {
                        if let Some(f) = &mut s.form {
                            f.file = files::usable(&value).then_some(value);
                        }
                    }
                    "new-file" | "new-ssh" | "new-rancher" => s.save_new(&value),
                    "remove" => s.remove(),
                    "relogin" => s.relogin(&value),
                    "refresh" => {
                        let name = s.profile.clone().unwrap_or_else(|| profiles::LOCAL.into());
                        s.open_profile(&name);
                    }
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
                    _ => {}
                }
            })
        }
    }

    export_extension!(Kubernetes);
}
