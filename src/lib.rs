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
mod deployments;
mod resources;
mod profiles;
mod hotbar;
mod parts;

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
    use std::collections::HashMap;

    use portix_extension::guest::portix::extension::{files as private_files, process, ssh, storage};
    use portix_extension::guest::{Guest, export_extension};
    use crate::parts::{BoxExt, boxed, heading, label, muted};
    use portix_extension::ui::{Card, Direction, Field, Hover, Key, Node, Place, Row, Status, Step, StepState, Style, Tab, TextSize, TextStyle, Token};
    use crate::resources::{self, ALL, LOGS, OVERVIEW};

    use crate::pods::{self, Pod};
    use crate::deployments::{self, Deployment};
    use crate::profiles::{self, Kind, Profile};
    use crate::{files, hotbar, logs, sources};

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

    /// Several kubectl runs for `source` at once; the answers in the same order.
    /// What kubectl calls one of a section's items, for a section with a
    /// page, a redeploy and a scale: deployments and statefulsets.
    fn workload(section: &str) -> Option<&'static str> {
        match section {
            "deployments" => Some("deployment"),
            "statefulsets" => Some("statefulset"),
            _ => None,
        }
    }

    fn kubectl_all(source: &Source, calls: Vec<Vec<String>>) -> Vec<Result<String, String>> {
        match source {
            Source::Server(id) => {
                let calls = calls.into_iter().map(|args| ssh::Call { command: "kubectl".into(), args }).collect::<Vec<_>>();
                ssh::run_all(id, &calls).into_iter().map(|r| r.map_err(|e| crate::short_error(&e))).collect()
            }
            _ => {
                let calls = calls
                    .into_iter()
                    .map(|args| match source {
                        Source::File(f) => ["--kubeconfig".to_owned(), f.clone()].into_iter().chain(args).collect(),
                        _ => args,
                    })
                    .map(|args| process::Call { command: "kubectl".into(), args })
                    .collect::<Vec<_>>();
                process::run_all(&calls)
                    .into_iter()
                    .map(|r| r.and_then(|out| if out.status == 0 { Ok(out.stdout) } else { Err(crate::short_error(&out.stderr)) }))
                    .collect()
            }
        }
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

    #[derive(Clone)]
    struct Context {
        name: String,
        source: Source,
    }

    /// The contexts of one source, its current one first.
    fn contexts_of(source: &Source) -> Result<Vec<Context>, String> {
        let current = kubectl(source, &["config", "current-context"]);
        let names = kubectl(source, &["config", "get-contexts", "-o", "name"]);
        contexts_from(source, current, names)
    }

    /// A kubeconfig's contexts from kubectl's answers, its current one first.
    fn contexts_from(source: &Source, current: Result<String, String>, names: Result<String, String>) -> Result<Vec<Context>, String> {
        let current = current.unwrap_or_default().trim().to_owned();
        let mut names: Vec<String> = names?.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
        names.sort_by_key(|n| *n != current);
        Ok(names.into_iter().map(|name| Context { name, source: source.clone() }).collect())
    }

    /// kubectl runs, each with its own kubeconfig, all at once; the answers in order.
    fn kubectl_each(calls: Vec<(Source, Vec<String>)>) -> Vec<Result<String, String>> {
        if let Some((Source::Server(id), _)) = calls.first() {
            let id = id.clone();
            return kubectl_all(&Source::Server(id), calls.into_iter().map(|c| c.1).collect());
        }
        let calls = calls
            .into_iter()
            .map(|(source, args)| match source {
                Source::File(f) => ["--kubeconfig".to_owned(), f].into_iter().chain(args).collect(),
                _ => args,
            })
            .collect();
        kubectl_all(&Source::Default, calls)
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
        /// About the last thing done, shown above the rest.
        notice: Option<String>,
        /// The clusters in the hotbar, in the user's order.
        tiles: Vec<hotbar::Tile>,
        /// The hotbar's clusters out of sight, by id: settings only.
        parked: HashMap<String, Cluster>,
        /// The id of the cluster in `cl`, once it is in the hotbar.
        on: Option<String>,
        /// What is on screen: a cluster, or the server list.
        cl: Cluster,
    }

    /// A connection being made: the context asked for and the steps done.
    #[derive(Default)]
    struct Dialing {
        want: Option<String>,
        done: Vec<Step>,
        contexts: Vec<Context>,
        error: Option<String>,
    }

    const DIAL: [(&str, &str); 3] = [("Server", "Connecting…"), ("kubectl", "Looking for kubectl…"), ("Cluster", "Asking the cluster…")];

    /// One cluster: where it runs, what is open in it, and what was read.
    #[derive(Default)]
    struct Cluster {
        /// What failed on its screen when it went out of sight: its tile's red dot.
        alert: Option<String>,
        /// What is open; none is the server list.
        target: Option<Target>,
        /// The connect steps, while the connection failed.
        steps: Option<Vec<Step>>,
        /// A connection being made, a step at a time.
        dialing: Option<Dialing>,
        contexts: Vec<Context>,
        context: Option<String>,
        namespaces: Vec<String>,
        /// A namespace, or [`ALL`].
        namespace: Option<String>,
        /// The section open: one of `resources::NAV`.
        section: String,
        /// The open section's table, or why kubectl could not list it.
        listing: Option<Result<resources::Table, String>>,
        /// The overview: its cards, and the warning events.
        overview: Option<(Vec<Card>, Result<Vec<Row>, String>)>,
        /// The pods last listed, and of which namespace: a log tab picks from them.
        pods: Vec<Pod>,
        pods_of: String,
        tabs: Vec<LogTab>,
        active: usize,
        next_tab: u32,
        /// Sections listed lately, by (section, namespace): going back to one
        /// within [`FRESH`] seconds shows it again without asking the cluster.
        seen: HashMap<(String, String), Seen>,
        /// Pods listed lately, by namespace, with when: a log tab switching
        /// back to a namespace within [`FRESH`] seconds picks from these.
        pods_seen: HashMap<String, (i64, Vec<Pod>)>,
        /// The pods shown were listed a while ago: the next log asks for them again alongside.
        relist: bool,
        /// The deployment opened from its table.
        deployment: Option<OpenDeployment>,
        /// Deployments ticked in their table (`namespace/name`), to redeploy together.
        checked: Vec<String>,
        /// The ticked deployments' redeploy, waiting to be confirmed.
        ask_checked: bool,
        /// Deployments redeployed or scaled lately: their page or list refreshes
        /// itself until each one's pods are all new and ready.
        rolling: Option<Rolling>,
    }

    /// A change being rolled out, watched.
    #[derive(Clone)]
    struct Rolling {
        kind: &'static str,
        /// `namespace/name` of each.
        ids: Vec<String>,
        since: i64,
    }

    /// A deployment's page: what was read, its YAML when shown, and a change
    /// waiting for the user to confirm it.
    struct OpenDeployment {
        /// What kubectl calls it: deployment or statefulset.
        kind: &'static str,
        /// `namespace/name`.
        id: String,
        read: Result<Deployment, String>,
        /// The Services and Ingresses that reach its pods.
        routes: Vec<deployments::Route>,
        yaml: Option<Result<String, String>>,
        /// The number of pods to scale to; 0 waits for the user to confirm it.
        ask: Option<u64>,
        /// The tab shown: pods, reached, containers, conditions or yaml.
        tab: String,
    }

    /// How long a section listed stays good to show again; Refresh asks anyway.
    const FRESH: i64 = 30;

    /// How long a rollout is watched before the page stops refreshing itself.
    const WATCH_ROLLOUT: i64 = 600;

    /// "1 pod", "3 pods".
    fn pod_count(n: u64) -> String {
        if n == 1 { "1 pod".into() } else { format!("{n} pods") }
    }

    /// A section as it was listed, with when.
    struct Seen {
        at: i64,
        listing: Option<Result<resources::Table, String>>,
        overview: Option<(Vec<Card>, Result<Vec<Row>, String>)>,
        pods: Option<(Vec<Pod>, String)>,
    }

    /// A log tab: every pod of a namespace, or one pod.
    struct LogTab {
        id: u32,
        namespace: String,
        /// None: every pod of the namespace.
        pod: Option<String>,
        container: Option<String>,
        containers: Vec<String>,
        /// One of `logs::WINDOWS`, or `logs::ABSOLUTE` for `from` and `to`.
        window: String,
        /// The absolute range's start and end, as RFC 3339 with the user's offset.
        from: Option<String>,
        to: Option<String>,
        live: bool,
        /// The log lines, with their timestamps, or why there are none.
        logs: Option<Result<Vec<String>, String>>,
        /// The number of the first line, for "Show all": it grows as lines go.
        first: usize,
        /// The line sent whole in its place, by number.
        full: Option<usize>,
        /// How far back the range reaches, in seconds since 1970; none when it has no start.
        start: Option<i64>,
        /// Older lines may still be there: scrolling up to the first line asks for them.
        more: bool,
    }

    /// Lines are numbered from here, so older lines put before them take
    /// lower numbers and a line keeps its number.
    const FIRST: usize = 1 << 30;

    impl LogTab {
        fn new(id: u32, namespace: String) -> LogTab {
            LogTab { id, namespace, pod: None, container: None, containers: Vec::new(), window: logs::WINDOWS[1].into(), from: None, to: None, live: false, logs: None, first: FIRST, full: None, start: None, more: false }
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

    /// Where a cluster runs, as its hotbar id starts.
    fn target_key(t: &Target) -> String {
        match t {
            Target::Local => "local".into(),
            Target::Server { id, .. } => format!("server/{id}"),
            Target::Saved(name) => format!("saved/{name}"),
        }
    }

    /// A cluster going out of sight keeps what was open in it, not what
    /// was read: the lines and tables go, all but a moment's worth of the
    /// sections seen, so coming back reads them anew.
    fn freeze(mut c: Cluster) -> Cluster {
        c.alert = error_of(&c);
        let t = now();
        c.listing = None;
        c.overview = None;
        c.pods.clear();
        c.pods_of.clear();
        c.relist = true;
        for tab in &mut c.tabs {
            tab.logs = None;
            tab.full = None;
        }
        c.seen.retain(|_, s| t - s.at < FRESH);
        c.pods_seen.retain(|_, (at, _)| t - *at < FRESH);
        c
    }

    /// What failed on a cluster's screen: a connect step, the section, the
    /// overview, the open deployment or the open log; none when all read fine.
    fn error_of(c: &Cluster) -> Option<String> {
        let step = c.steps.as_ref().and_then(|s| s.iter().find(|s| s.state == StepState::Failed)).map(|s| s.detail.clone());
        let deployment = c.deployment.as_ref().and_then(|d| d.read.as_ref().err().cloned());
        let screen = match c.section.as_str() {
            LOGS => c.tabs.get(c.active).and_then(|t| t.logs.as_ref()).and_then(|l| l.as_ref().err().cloned()),
            OVERVIEW => c.overview.as_ref().and_then(|(cards, warnings)| cards.iter().find(|k| k.badge.is_empty()).map(|k| k.subtitle.clone()).or_else(|| warnings.as_ref().err().cloned())),
            _ => c.listing.as_ref().and_then(|l| l.as_ref().err().cloned()),
        };
        step.or(deployment).or(screen)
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
            self.cl.contexts.iter().find(|c| Some(&c.name) == self.cl.context.as_ref())
        }

        fn source(&self) -> Source {
            self.selected().map_or(Source::Default, |c| c.source.clone())
        }

        fn context(&self) -> String {
            self.cl.context.clone().unwrap_or_default()
        }

        /// How the server was reached, as its connect step says.
        fn reached(&self, t: &Target) -> String {
            match t {
                Target::Server { .. } => "Connected over SSH".to_owned(),
                Target::Local => "This computer".to_owned(),
                Target::Saved(_) => self.saved_profile().map_or("Saved", |p| p.kind.label()).to_owned(),
            }
        }

        /// A cluster that stopped answering shows its connect steps, the
        /// screen it was on kept behind them for Try again.
        fn check_reach(&mut self) {
            self.cl.steps = None;
            let Some(t) = self.cl.target.clone() else { return };
            if let Some(e) = error_of(&self.cl).filter(|e| sources::out_of_reach(e)) {
                self.cl.steps = Some(vec![step("Server", Ok(self.reached(&t))), step("kubectl", Ok("Ran".to_owned())), step("Cluster", Err(e))]);
            }
        }

        fn saved_profile(&self) -> Option<&Profile> {
            match &self.cl.target {
                Some(Target::Saved(n)) => self.profiles.iter().find(|p| &p.name == n),
                _ => None,
            }
        }

        /// Back to the server list, reading it again; the cluster that was
        /// open stays in the hotbar. Clusters whose server or connection is
        /// gone leave it.
        fn list(&mut self) {
            self.loaded = true;
            self.park();
            self.servers = ssh::profiles().into_iter().map(|p| (p.id, p.name, p.group)).collect();
            self.profiles = saved();
            let before = self.tiles.len();
            let (servers, profiles) = (&self.servers, &self.profiles);
            self.tiles = hotbar::keep_known(std::mem::take(&mut self.tiles), |t| {
                t == "local" || t.strip_prefix("server/").is_some_and(|id| servers.iter().any(|s| s.0 == id)) || t.strip_prefix("saved/").is_some_and(|n| profiles.iter().any(|p| p.name == n))
            });
            if self.tiles.len() != before {
                let tiles = &self.tiles;
                self.parked.retain(|id, _| tiles.iter().any(|t| &t.id == id));
            }
        }

        /// The cluster on screen goes out of sight with its settings only;
        /// one not in the hotbar is let go.
        fn park(&mut self) {
            let cl = std::mem::take(&mut self.cl);
            if let Some(id) = self.on.take() {
                self.parked.insert(id, freeze(cl));
            }
        }

        /// The cluster on screen, once it opened a context, joins the hotbar.
        fn adopt(&mut self) {
            let (Some(t), Some(ctx)) = (&self.cl.target, &self.cl.context) else { return };
            let tile = hotbar::Tile::new(&target_key(t), ctx);
            self.parked.remove(&tile.id);
            if !self.tiles.iter().any(|x| x.id == tile.id) {
                self.tiles.push(tile.clone());
            }
            self.on = Some(tile.id);
        }

        /// A hotbar cluster on screen again: as it was left, its section and
        /// open log read anew; one not read since Portix started connects first.
        fn open_cluster(&mut self, id: &str) {
            if self.on.as_deref() == Some(id) && self.cl.steps.is_none() {
                return;
            }
            let Some(tile) = self.tiles.iter().find(|t| t.id == id).cloned() else { return };
            self.form = None;
            self.park();
            match self.parked.remove(id) {
                Some(cl) if !cl.contexts.is_empty() => {
                    self.cl = cl;
                    self.on = Some(tile.id);
                    self.cl.steps = None;
                    // A log section loads its open tab, whose lines were let go.
                    self.show_section();
                }
                _ => match self.target_from(&tile.target) {
                    Some(t) => self.connect_to(t, Some(&tile.title)),
                    None => self.list(),
                },
            }
        }

        /// Another context of the same server: a cluster of its own.
        fn switch_context(&mut self, ctx: String) {
            let Some(t) = self.cl.target.clone() else { return };
            let id = hotbar::cluster_id(&target_key(&t), &ctx);
            if self.parked.get(&id).is_some_and(|c| !c.contexts.is_empty()) {
                return self.open_cluster(&id);
            }
            // Same server and kubectl: only the cluster is asked.
            let contexts = std::mem::take(&mut self.cl.contexts);
            let done = vec![step("Server", Ok(self.reached(&t))), step("kubectl", Ok("Ran".to_owned()))];
            self.connect_to(t, Some(&ctx));
            self.cl.dialing = Some(Dialing { want: Some(ctx), done, contexts, error: None });
        }

        fn remove_tile(&mut self, id: &str) {
            let Some(at) = self.tiles.iter().position(|t| t.id == id) else { return };
            self.tiles.remove(at);
            self.parked.remove(id);
            if self.on.as_deref() == Some(id) {
                self.on = None;
                self.cl = Cluster::default();
                match hotbar::after_remove(&self.tiles, at) {
                    Some(next) => self.open_cluster(&next),
                    None => self.list(),
                }
            }
        }

        /// A tile's target as it is now: None when its server or connection is gone.
        fn target_from(&self, key: &str) -> Option<Target> {
            if key == "local" {
                return Some(Target::Local);
            }
            if let Some(id) = key.strip_prefix("server/") {
                return self.servers.iter().find(|s| s.0 == id).map(|s| Target::Server { id: s.0.clone(), name: s.1.clone() });
            }
            let name = key.strip_prefix("saved/")?;
            self.profiles.iter().any(|p| p.name == name).then(|| Target::Saved(name.to_owned()))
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
            self.connect_to(target, None)
        }

        /// As [`connect`](Self::connect), opening context `want` when the
        /// server has it, else its current one. The steps show as they go:
        /// each is the next event the steps screen sends.
        fn connect_to(&mut self, target: Target, want: Option<&str>) {
            self.park();
            self.form = None;
            self.cl.target = Some(target);
            // Kept while connecting, so Try again asks for the same context.
            self.cl.context = want.map(str::to_owned);
            self.cl.dialing = Some(Dialing { want: want.map(str::to_owned), ..Dialing::default() });
        }

        /// The next connect step: the server, then kubectl, then the
        /// cluster. All done opens it; a failed step stays on screen.
        fn dial(&mut self) {
            let (Some(target), Some(mut d)) = (self.cl.target.clone(), self.cl.dialing.take()) else { return };
            let (sources, client) = match &target {
                Target::Local => (vec![Source::Default], Source::Default),
                Target::Server { id, .. } => (vec![Source::Server(id.clone())], Source::Server(id.clone())),
                Target::Saved(name) => match self.profiles.iter().find(|p| &p.name == name) {
                    Some(p) if p.kind == Kind::Rancher => (p.files.iter().map(|f| Source::File(f.clone())).collect(), Source::Default),
                    Some(p) => (vec![Source::File(p.target.clone())], Source::Default),
                    None => return self.list(),
                },
            };
            let label = DIAL[d.done.len().min(2)].0;
            let mut namespaces = Vec::new();
            let mut chosen = None;
            let result = match d.done.len() {
                0 => match &target {
                    Target::Server { id, .. } => ssh::run(id, "echo", &["portix-connected".to_owned()]).map(|_| self.reached(&target)),
                    _ => Ok(self.reached(&target)),
                },
                1 => {
                    // kubectl's version and every kubeconfig's contexts, asked all at once.
                    let strs = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
                    let mut calls = vec![(client, strs(&["version", "--client", "-o", "json"]))];
                    for source in &sources {
                        calls.push((source.clone(), strs(&["config", "current-context"])));
                        calls.push((source.clone(), strs(&["config", "get-contexts", "-o", "name"])));
                    }
                    let mut answers = kubectl_each(calls).into_iter();
                    let client = answers.next().unwrap_or_else(|| Err("kubectl gave no answer.".into())).map(|j| sources::version_of(&j, "clientVersion").map_or("Found".to_owned(), |v| format!("kubectl {v}")));
                    for source in &sources {
                        let (current, names) = (answers.next().unwrap_or(Ok(String::new())), answers.next().unwrap_or_else(|| Err("kubectl gave no answer.".into())));
                        match contexts_from(source, current, names) {
                            Ok(c) => d.contexts.extend(c),
                            Err(e) => d.error = Some(e),
                        }
                    }
                    client.map_err(|e| format!("kubectl did not run: {e}"))
                }
                _ => {
                    // The namespaces answer for the cluster and are needed next anyway;
                    // a user who may not list them is asked the version instead.
                    // The context asked for answers for the cluster; else the first.
                    let pick = d.want.as_deref().and_then(|w| d.contexts.iter().find(|c| c.name == w)).or(d.contexts.first());
                    chosen = pick.map(|c| c.name.clone());
                    match pick {
                        None => Err(d.error.take().unwrap_or_else(|| "kubectl has no contexts here.".into())),
                        Some(c) => match kubectl(&c.source, &["--context", &c.name, "get", "namespaces", "-o", "json", "--request-timeout=10s"]).and_then(|b| pods::parse_namespaces(&b)) {
                            Ok(ns) => {
                                namespaces = ns;
                                Ok(format!("{} · {} namespaces", c.name, namespaces.len()))
                            }
                            Err(_) => kubectl(&c.source, &["--context", &c.name, "version", "-o", "json", "--request-timeout=10s"])
                                .map(|j| format!("{} · {}", c.name, sources::version_of(&j, "serverVersion").unwrap_or_else(|| "answered".into()))),
                        },
                    }
                }
            };
            let ok = result.is_ok();
            d.done.push(step(label, result));
            if !ok {
                let at_cluster = d.done.len() == DIAL.len();
                let mut steps = d.done;
                steps.extend(DIAL[steps.len()..].iter().map(|(l, _)| waiting(l)));
                self.cl.steps = Some(steps);
                // A context that failed is a tile all the same, red dot and all;
                // one on the server list only after its server answered.
                if at_cluster && d.want.is_some() {
                    self.adopt();
                } else if let Some(id) = d.want.as_deref().map(|w| hotbar::cluster_id(&target_key(&target), w)).filter(|id| self.tiles.iter().any(|t| &t.id == id)) {
                    self.parked.remove(&id);
                    self.on = Some(id);
                }
                return;
            }
            if d.done.len() < DIAL.len() {
                self.cl.dialing = Some(d);
                return;
            }
            self.cl.contexts = d.contexts;
            self.cl.context = chosen;
            self.cl.namespaces = namespaces;
            self.open_context();
            self.adopt();
        }

        /// The server and, once known, the context being connected to.
        fn dialing_name(&self) -> String {
            let name = self.cl.target.as_ref().map(Target::name).unwrap_or_default();
            match &self.cl.context {
                Some(c) => format!("{name} · {c}"),
                None => name,
            }
        }

        /// A connection being made: the steps so far, the next one running.
        fn connecting(&self, d: &Dialing) -> Node {
            let mut steps = d.done.clone();
            steps.extend(DIAL[steps.len()..].iter().enumerate().map(|(i, (l, doing))| Step { detail: if i == 0 { (*doing).to_owned() } else { String::new() }, ..waiting(l) }));
            let mut parts = Vec::new();
            self.notice(&mut parts);
            parts.push(Node::text(format!("Connecting to {}", self.dialing_name()), TextStyle::Title));
            parts.push(Node::Steps { steps, next: Some("dial".into()) });
            parts.push(Node::row(vec![Node::Button { id: "back".into(), label: "Back to servers".into(), primary: false }]));
            Node::column(parts)
        }

        /// A context opens on its overview, every namespace at once.
        fn open_context(&mut self) {
            self.cl.namespace = Some(ALL.into());
            self.cl.section = OVERVIEW.into();
            self.cl.tabs.clear();
            self.cl.pods.clear();
            self.cl.pods_of.clear();
            self.cl.seen.clear();
            self.cl.pods_seen.clear();
            self.cl.deployment = None;
            if self.cl.namespaces.is_empty() {
                self.load_namespaces();
            }
            self.load_section();
        }

        fn load_namespaces(&mut self) {
            // Some users may list pods in a namespace but not list namespaces: keep the one we have.
            let (source, ctx) = (self.source(), self.context());
            self.cl.namespaces = kubectl(&source, &["--context", &ctx, "get", "namespaces", "-o", "json"])
                .and_then(|b| pods::parse_namespaces(&b))
                .unwrap_or_else(|_| self.cl.namespace.iter().filter(|n| *n != ALL).cloned().collect());
        }

        fn ns(&self) -> String {
            self.cl.namespace.clone().unwrap_or_else(|| ALL.into())
        }

        /// The namespace a new log tab reads: every namespace is too many,
        /// so then the first one with pods that is not the cluster's own.
        fn log_ns(&self) -> String {
            let ns = self.ns();
            if ns != ALL {
                return ns;
            }
            let system = |n: &str| n.starts_with("kube-") || n.starts_with("cattle-") || n.starts_with("fleet-") || n.ends_with("-system") || n.is_empty();
            self.cl.pods.iter().map(|p| p.namespace.as_str()).find(|n| !system(n)).unwrap_or("default").to_owned()
        }

        /// kubectl's answer listing `kind` in the namespace chosen.
        fn get(&self, kind: &str, namespace: &str) -> Result<String, String> {
            let (source, ctx) = (self.source(), self.context());
            let mut args = vec!["--context".to_owned(), ctx];
            args.extend(resources::args(kind, namespace));
            kubectl(&source, &args.iter().map(String::as_str).collect::<Vec<_>>())
        }

        /// Several lists at once, by (kind, namespace); the answers in order.
        fn get_all(&self, wanted: &[(&str, &str)]) -> Vec<Result<String, String>> {
            let (source, ctx) = (self.source(), self.context());
            let calls = wanted
                .iter()
                .map(|(kind, ns)| {
                    let mut a = vec!["--context".to_owned(), ctx.clone()];
                    a.extend(resources::args(kind, ns));
                    a
                })
                .collect();
            kubectl_all(&source, calls)
        }

        fn load_pods(&mut self, namespace: &str) -> Result<(), String> {
            let pods = self.get("pods", namespace).and_then(|b| pods::parse_pods(&b))?;
            self.keep_pods(namespace, pods);
            Ok(())
        }

        /// The pods of `ns` were listed within [`FRESH`] seconds.
        fn pods_fresh(&self, ns: &str) -> bool {
            self.cl.pods_of == ns && [ns, ALL].iter().filter_map(|k| self.cl.pods_seen.get(*k)).any(|(at, _)| now() - at < FRESH)
        }

        fn keep_pods(&mut self, namespace: &str, pods: Vec<Pod>) {
            self.cl.pods_seen.insert(namespace.to_owned(), (now(), pods.clone()));
            self.cl.pods = pods;
            self.cl.pods_of = namespace.to_owned();
        }

        /// The open section: as listed a moment ago, or from the cluster.
        fn show_section(&mut self) {
            let key = (self.cl.section.clone(), self.ns());
            match self.cl.seen.get(&key) {
                Some(seen) if now() - seen.at < FRESH => {
                    self.cl.listing = seen.listing.clone();
                    self.cl.overview = seen.overview.clone();
                    if let Some((pods, of)) = seen.pods.clone() {
                        self.cl.pods = pods;
                        self.cl.pods_of = of;
                    }
                }
                _ => self.load_section(),
            }
        }

        /// The open section again, from the cluster; kept when it listed fine.
        fn load_section(&mut self) {
            self.fetch_section();
            self.check_reach();
            let ok = match self.cl.section.as_str() {
                LOGS => false,
                OVERVIEW => self.cl.overview.as_ref().is_some_and(|(cards, _)| cards.iter().all(|c| !c.badge.is_empty())),
                _ => matches!(self.cl.listing, Some(Ok(_))),
            };
            let key = (self.cl.section.clone(), self.ns());
            if ok {
                let pods = matches!(self.cl.section.as_str(), OVERVIEW | "pods").then(|| (self.cl.pods.clone(), self.cl.pods_of.clone()));
                self.cl.seen.insert(key, Seen { at: now(), listing: self.cl.listing.clone(), overview: self.cl.overview.clone(), pods });
            } else {
                self.cl.seen.remove(&key);
            }
        }

        fn fetch_section(&mut self) {
            let (now, ns) = (now(), self.ns());
            let all = ns == ALL;
            match self.cl.section.clone().as_str() {
                OVERVIEW => {
                    // Nodes, pods and events, asked all at once.
                    let mut got = self.get_all(&[("nodes", &ns), ("pods", &ns), ("events", &ns)]).into_iter();
                    let mut next = || got.next().unwrap_or_else(|| Err("kubectl gave no answer.".into()));
                    let (nodes, pods, events) = (next(), next(), next());
                    let nodes = nodes.and_then(|b| resources::table("nodes", &b, now, false));
                    let pods = pods.and_then(|b| pods::parse_pods(&b)).map(|p| {
                        self.keep_pods(&ns, p);
                        resources::pod_table(&self.cl.pods, now, false)
                    });
                    let events = events.and_then(|b| resources::table("events", &b, now, all));
                    let card = |id: &str, title: &str, t: &Result<resources::Table, String>, say: &dyn Fn(usize, usize, usize) -> String| {
                        let (subtitle, badge) = match t {
                            Ok(t) => {
                                let (ok, warn, bad) = resources::counts(&t.rows);
                                (say(ok, warn, bad), t.rows.len().to_string())
                            }
                            Err(e) => (e.clone(), String::new()),
                        };
                        Card { id: id.into(), title: title.into(), subtitle, badge }
                    };
                    let cards = vec![
                        card("nodes", "Nodes", &nodes, &|ok, warn, bad| format!("{ok} of {} ready", ok + warn + bad)),
                        card("pods", "Pods", &pods, &|ok, warn, bad| format!("{ok} fine · {warn} starting · {bad} failing")),
                        card("events", "Warnings", &events, &|_, warn, _| format!("{warn} warning events")),
                    ];
                    let warnings = events.map(|t| {
                        let mut columns = t.rows;
                        columns.retain(|r| r.status == Some(Status::Warning));
                        columns.truncate(200);
                        columns
                    });
                    self.cl.overview = Some((cards, warnings));
                }
                LOGS => {
                    if self.cl.tabs.is_empty() {
                        self.add_tab();
                    } else if self.tab().is_some_and(|t| t.logs.is_none()) {
                        self.load_logs();
                    }
                }
                "pods" => {
                    let loaded = self.load_pods(&ns);
                    self.cl.listing = Some(loaded.map(|_| resources::pod_table(&self.cl.pods, now, all)));
                }
                kind => self.cl.listing = Some(self.get(kind, &ns).and_then(|b| resources::table(kind, &b, now, all))),
            }
        }

        /// kubectl's answer for one deployment or statefulset, as JSON or YAML.
        fn one_deployment(&self, kind: &str, ns: &str, name: &str, format: &str) -> Result<String, String> {
            let (source, ctx) = (self.source(), self.context());
            kubectl(&source, &["--context", &ctx, "--namespace", ns, "get", kind, name, "-o", format])
        }

        /// A deployment's or statefulset's page, by `namespace/name`, read again.
        fn open_deployment(&mut self, kind: &'static str, id: &str) {
            let Some((ns, name)) = id.split_once('/') else { return };
            // The deployment and what may reach it, asked together.
            let (source, ctx) = (self.source(), self.context());
            let with_context = |args: Vec<String>| ["--context".to_owned(), ctx.clone()].into_iter().chain(args).collect::<Vec<_>>();
            let one = ["--namespace", ns, "get", kind, name, "-o", "json"].map(String::from).to_vec();
            let mut answers = kubectl_all(&source, vec![with_context(one), with_context(resources::args("services", ns)), with_context(resources::args("ingresses", ns))]).into_iter();
            let read = answers.next().unwrap_or_else(|| Err("Nothing ran.".into())).and_then(|b| deployments::parse(&b));
            let services = answers.next().and_then(Result::ok).unwrap_or_default();
            let ingresses = answers.next().and_then(Result::ok).unwrap_or_default();
            let routes = read.as_ref().map(|d| deployments::routes(&d.pod_labels, &services, &ingresses)).unwrap_or_default();
            self.pods_for(ns);
            let tab = self.cl.deployment.as_ref().filter(|o| o.id == id).map_or_else(|| "pods".to_owned(), |o| o.tab.clone());
            let yaml = (tab == "yaml").then(|| self.one_deployment(kind, ns, name, "yaml"));
            self.cl.deployment = Some(OpenDeployment { kind, id: id.to_owned(), read, routes, yaml, ask: None, tab });
        }

        /// The change the user confirmed, then the page read again.
        fn change_deployment(&mut self) {
            let Some(open) = &self.cl.deployment else { return };
            let (Some(ask), Some((ns, name))) = (open.ask, open.id.split_once('/')) else { return };
            let (kind, id, ns, name) = (open.kind, open.id.clone(), ns.to_owned(), name.to_owned());
            let (source, ctx) = (self.source(), self.context());
            let count = ask.to_string();
            let ran = kubectl(&source, &["--context", &ctx, "--namespace", &ns, "scale", kind, &name, "--replicas", &count]);
            if ran.is_ok() {
                self.cl.rolling = Some(Rolling { kind, ids: vec![id.clone()], since: now() });
            }
            self.notice = Some(match ran {
                Ok(_) => format!("Scaled {name} to {}.", pod_count(ask)),
                Err(e) => e,
            });
            // What was listed before the change is not true any more.
            self.cl.seen.retain(|(section, _), _| workload(section).is_none() && section != "pods" && section != OVERVIEW);
            self.cl.pods_seen.remove(&ns);
            self.cl.pods_of.clear();
            self.open_deployment(kind, &id);
        }

        /// The ticked deployments or statefulsets redeployed together, once confirmed.
        fn redeploy_checked(&mut self) {
            let Some(kind) = workload(&self.cl.section) else { return };
            let (source, ctx) = (self.source(), self.context());
            let ids = std::mem::take(&mut self.cl.checked);
            self.cl.ask_checked = false;
            let calls = ids
                .iter()
                .filter_map(|id| id.split_once('/'))
                .map(|(ns, name)| ["--context", &ctx, "--namespace", ns, "rollout", "restart", kind, name].map(String::from).to_vec())
                .collect();
            let answers = kubectl_all(&source, calls);
            let failed: Vec<String> = ids.iter().zip(&answers).filter_map(|(id, a)| a.as_ref().err().map(|e| format!("{id}: {e}"))).collect();
            let started: Vec<String> = ids.iter().zip(&answers).filter(|(_, a)| a.is_ok()).map(|(id, _)| id.clone()).collect();
            if !started.is_empty() {
                self.cl.rolling = Some(Rolling { kind, ids: started, since: now() });
            }
            self.notice = Some(match failed.len() {
                0 if ids.len() == 1 => format!("Redeployed {}: its pods are replaced one by one.", ids[0].split_once('/').map_or(ids[0].as_str(), |(_, n)| n)),
                0 => format!("Redeployed {} {kind}s: their pods are replaced one by one.", ids.len()),
                n => format!("{n} of {} could not be redeployed. {}", ids.len(), failed.join(" · ")),
            });
            self.cl.seen.retain(|(section, _), _| workload(section).is_none() && section != "pods" && section != OVERVIEW);
            self.cl.pods_seen.clear();
            self.cl.pods_of.clear();
            self.load_section();
        }

        /// The rollout being watched, when the page shown is about it: the
        /// deployment's own page, or the list it was ticked in.
        fn rolling_here(&self) -> Option<&Rolling> {
            let r = self.cl.rolling.as_ref()?;
            let here = match &self.cl.deployment {
                Some(o) => r.ids.contains(&o.id),
                None => workload(&self.cl.section) == Some(r.kind),
            };
            here.then_some(r)
        }

        /// Every 2 seconds while a rollout shows: the page read again, and
        /// the watch ends once every pod is new and ready.
        fn rollout_tick(&mut self) {
            let Some(r) = self.rolling_here().cloned() else { return };
            let names = r.ids.iter().map(|id| id.split_once('/').map_or(id.as_str(), |(_, n)| n)).collect::<Vec<_>>().join(", ");
            if now() - r.since > WATCH_ROLLOUT {
                self.cl.rolling = None;
                self.notice = Some(format!("{names} is still rolling out after {} minutes. Refresh to see how it goes.", WATCH_ROLLOUT / 60));
                return;
            }
            self.cl.pods_seen.clear();
            self.cl.pods_of.clear();
            let settled = match self.cl.deployment.as_ref().map(|o| (o.kind, o.id.clone())) {
                Some((kind, id)) => {
                    self.open_deployment(kind, &id);
                    self.cl.deployment.as_ref().is_some_and(|o| o.read.as_ref().is_ok_and(|d| d.settled))
                }
                None => {
                    let (source, ctx) = (self.source(), self.context());
                    let calls = r.ids.iter().filter_map(|id| id.split_once('/')).map(|(ns, name)| ["--context", &ctx, "--namespace", ns, "get", r.kind, name, "-o", "json"].map(String::from).to_vec()).collect();
                    let settled = kubectl_all(&source, calls).iter().all(|a| a.as_ref().ok().and_then(|b| deployments::parse(b).ok()).is_some_and(|d| d.settled));
                    self.cl.seen.retain(|(section, _), _| workload(section).is_none());
                    self.load_section();
                    settled
                }
            };
            if settled {
                self.cl.rolling = None;
                self.notice = Some(format!("Rolled out {names}: every pod is new and ready."));
            }
        }

        fn open_section(&mut self, section: &str) {
            if resources::known(section) {
                self.cl.deployment = None;
                self.cl.checked.clear();
                self.cl.ask_checked = false;
                self.cl.section = section.to_owned();
                self.show_section();
            }
        }

        fn tab(&self) -> Option<&LogTab> {
            self.cl.tabs.get(self.cl.active)
        }

        fn tab_mut(&mut self) -> Option<&mut LogTab> {
            self.cl.tabs.get_mut(self.cl.active)
        }

        /// A new tab with every pod of the namespace.
        fn add_tab(&mut self) {
            self.cl.next_tab += 1;
            let ns = self.log_ns();
            self.cl.tabs.push(LogTab::new(self.cl.next_tab, ns.clone()));
            self.cl.active = self.cl.tabs.len() - 1;
            self.pods_for(&ns);
            self.load_logs();
        }

        /// The pods a tab picks from are the ones of its namespace.
        fn pods_for(&mut self, ns: &str) {
            if self.cl.pods_of == ns {
                return;
            }
            // Every namespace's pods, listed a moment ago by the overview, hold this one's.
            let fresh = |seen: Option<&(i64, Vec<Pod>)>| seen.filter(|(at, _)| now() - at < FRESH).map(|(_, p)| p.clone());
            let known = fresh(self.cl.pods_seen.get(ns)).or_else(|| fresh(self.cl.pods_seen.get(ALL)).map(|all| all.into_iter().filter(|p| p.namespace == ns).collect()));
            // Listed longer ago: the log starts from those at once, and they are listed again with it.
            let old = |seen: Option<&(i64, Vec<Pod>)>| seen.map(|(_, p)| p.clone());
            let stale = || old(self.cl.pods_seen.get(ns)).or_else(|| old(self.cl.pods_seen.get(ALL)).map(|all| all.into_iter().filter(|p| p.namespace == ns).collect()));
            // An empty old list may just predate the pods: that one is asked first.
            match known.map(|p| (p, false)).or_else(|| stale().filter(|p: &Vec<Pod>| !p.is_empty()).map(|p| (p, true))) {
                Some((pods, relist)) => {
                    self.cl.pods = pods;
                    self.cl.pods_of = ns.to_owned();
                    self.cl.relist = relist;
                }
                None => {
                    let _ = self.load_pods(ns);
                }
            }
        }

        fn select_tab(&mut self, id: &str) {
            let Some(ix) = self.cl.tabs.iter().position(|t| t.id.to_string() == id) else { return };
            self.cl.active = ix;
            let ns = self.cl.tabs[ix].namespace.clone();
            self.pods_for(&ns);
        }

        fn close_tab(&mut self, id: &str) {
            let Some(ix) = self.cl.tabs.iter().position(|t| t.id.to_string() == id) else { return };
            self.cl.tabs.remove(ix);
            if self.cl.tabs.is_empty() {
                return self.add_tab();
            }
            if self.cl.active >= ix && self.cl.active > 0 {
                self.cl.active -= 1;
            }
            let id = self.cl.tabs[self.cl.active].id.to_string();
            self.select_tab(&id);
        }

        /// The tab shows every pod of `ns`.
        fn show_all(&mut self, ns: String) {
            self.pods_for(&ns);
            let Some(t) = self.tab_mut() else { return };
            t.namespace = ns;
            t.pod = None;
            t.container = None;
            t.containers.clear();
            self.load_logs();
        }

        /// A pod's log, by `namespace/name`: in its own tab, or in the one open.
        fn open_pod(&mut self, id: &str, new_tab: bool) {
            let Some((ns, name)) = id.split_once('/') else { return };
            let containers = self.cl.pods.iter().find(|p| p.namespace == ns && p.name == name).map(|p| p.containers.clone()).unwrap_or_default();
            self.cl.section = LOGS.into();
            if new_tab {
                if let Some(ix) = self.cl.tabs.iter().position(|t| t.namespace == ns && t.pod.as_deref() == Some(name)) {
                    self.cl.active = ix;
                    return self.load_logs();
                }
                self.cl.next_tab += 1;
                self.cl.tabs.push(LogTab::new(self.cl.next_tab, ns.to_owned()));
                self.cl.active = self.cl.tabs.len() - 1;
            }
            let Some(t) = self.tab_mut() else { return };
            t.namespace = ns.to_owned();
            t.pod = Some(name.to_owned());
            t.container = containers.first().cloned();
            t.containers = containers;
            self.load_logs();
        }

        /// kubectl logs for a tab, with `window`, in time order.
        /// With a range's end, `until`, the oldest lines up to it.
        fn logs_since(&self, tab: &LogTab, window: &[String], until: Option<i64>) -> Result<String, String> {
            let (source, ctx) = (self.source(), self.context());
            // Every pod: each on its own, all at once, when the pods are known.
            if tab.pod.is_none() && self.cl.pods_of == tab.namespace {
                let calls: Vec<Vec<String>> = self
                    .cl.pods
                    .iter()
                    .filter(|p| p.namespace == tab.namespace)
                    .map(|p| {
                        let head = ["--context", &ctx, "--namespace", &tab.namespace, "logs", &p.name, "--all-containers", "--prefix", "--timestamps"];
                        head.iter().map(|a| a.to_string()).chain(window.iter().cloned()).collect()
                    })
                    .collect();
                // A pod that cannot give its log (still starting) is left out, as --ignore-errors does.
                // Eight pods at a time, keeping only the newest lines between, so many
                // pods' whole logs are never held at once.
                let (mut kept, mut error) = (String::new(), None);
                for chunk in calls.chunks(8) {
                    let answers = kubectl_all(&source, chunk.to_vec());
                    error = error.or_else(|| answers.iter().find_map(|a| a.as_ref().err()).cloned());
                    let texts: Vec<&str> = std::iter::once(kept.as_str()).chain(answers.iter().filter_map(|a| a.as_ref().ok()).map(String::as_str)).collect();
                    kept = logs::pick(&texts, until);
                }
                return match error {
                    Some(e) if kept.trim().is_empty() => Err(e),
                    _ => Ok(kept),
                };
            }
            let mut args = vec!["--context", &ctx, "--namespace", &tab.namespace, "logs"];
            match &tab.pod {
                Some(pod) => {
                    let Some(container) = &tab.container else { return Err("This pod has no container.".into()) };
                    args.extend([pod.as_str(), "--container", container, "--timestamps"]);
                }
                None => args.extend(logs::ALL_PODS_ARGS),
            }
            args.extend(window.iter().map(String::as_str));
            let got = kubectl_all(&source, vec![args.iter().map(|a| a.to_string()).collect()]).pop().unwrap_or_else(|| Err("kubectl gave no answer.".into()));
            got.map(|t| if logs::no_pods(&t) { String::new() } else { logs::pick(&[&t], until) })
        }

        /// The tab's log again, from the time chosen.
        fn load_logs(&mut self) {
            let Some(ns) = self.tab().map(|t| t.namespace.clone()) else { return };
            // A pod restarted or replaced since the list was read is read too.
            if self.cl.relist || !self.pods_fresh(&ns) {
                let _ = self.load_pods(&ns);
                self.cl.relist = false;
            }
            let Some(tab) = self.tab() else { return };
            let range = tab.window == logs::ABSOLUTE;
            let loaded = if range && tab.from.is_none() {
                None
            } else {
                let until = logs::range_end(tab.to.as_deref().filter(|_| range), now());
                let window = logs::window_args(&tab.window, tab.from.as_deref(), until);
                let got = self.logs_since(tab, &window, until);
                Some(got.map(|text| {
                    let mut lines = Vec::new();
                    logs::merge(&mut lines, &text);
                    lines
                }))
            };
            let at = now();
            if let Some(t) = self.tab_mut() {
                // The new lines get new numbers: a "Show all" sent for an old one finds nothing.
                t.first += t.logs.as_ref().and_then(|l| l.as_ref().ok()).map_or(0, Vec::len);
                t.logs = loaded;
                t.full = None;
                // A range read forward from its start has nothing older; others may.
                let forward = range && logs::range_end(t.to.as_deref(), at).is_some();
                t.start = if range { t.from.as_deref().and_then(logs::utc_secs) } else { logs::window_secs(&t.window).map(|w| at - w) };
                t.more = !forward && t.logs.as_ref().is_some_and(|l| l.as_ref().is_ok_and(|l| !l.is_empty()));
            }
            self.check_reach();
        }

        /// A live log's tick: the lines since the newest one shown.
        fn follow(&mut self) {
            let Some((ns, pod)) = self.tab().map(|t| (t.namespace.clone(), t.pod.clone())) else { return };
            // New pods join "All pods"; a pod replaced by a new one stops here.
            if !self.pods_fresh(&ns) && self.load_pods(&ns).is_ok() {
                if let Some(pod) = pod.filter(|p| !self.cl.pods.iter().any(|q| &q.name == p)) {
                    if let Some(t) = self.tab_mut() {
                        t.live = false;
                    }
                    return self.notice = Some(format!("{pod} is gone, maybe restarted as a new pod. Pick it in Pod to follow its log."));
                }
            }
            let Some(tab) = self.tab() else { return };
            let Some(Ok(lines)) = &tab.logs else { return };
            let window: Vec<String> = match logs::last_time(lines) {
                Some(t) => vec!["--since-time".into(), t.into(), "--tail".into(), logs::LINES_ARG.into()],
                None => vec!["--since".into(), "5s".into(), "--tail".into(), logs::LINES_ARG.into()],
            };
            let got = self.logs_since(tab, &window, None);
            let Some(t) = self.tab_mut() else { return };
            match got {
                Ok(text) => {
                    if let Some(Ok(lines)) = &mut t.logs {
                        t.first += logs::merge(lines, &text);
                    }
                }
                // The pod went away or the cluster stopped answering: stop following and say why.
                Err(e) => {
                    t.live = false;
                    self.notice = Some(format!("Live log stopped: {e}"));
                }
            }
        }

        /// The lines written before the oldest one shown, put before it. The
        /// span asked for widens when it held none, until the range's start.
        fn load_older(&mut self) {
            let Some(tab) = self.tab() else { return };
            let Some(Ok(lines)) = &tab.logs else { return };
            let (Some(oldest), Some(newest)) = (lines.iter().find_map(|l| logs::time_of(l)), logs::last_time(lines)) else { return };
            let (oldest, newest, count, start) = (oldest.to_owned(), newest.to_owned(), lines.len(), tab.start);
            let mut got = String::new();
            let mut reached = false;
            // ponytail: a pod with more than LIMIT_ARG bytes in the span keeps only its
            // first part, leaving a gap before the oldest line; a narrower span would fill it.
            for widen in [1, 4, 16] {
                let (since, at) = logs::older_since(&oldest, &newest, (count / widen).max(1), start);
                reached = start.is_some_and(|s| at <= s);
                let window = vec!["--since-time".into(), since, "--limit-bytes".into(), logs::LIMIT_ARG.into()];
                let Some(tab) = self.tab() else { return };
                match self.logs_since(tab, &window, None) {
                    Ok(text) => got = logs::older(&[&text], &oldest),
                    Err(e) => return self.notice = Some(format!("Could not read older lines: {e}")),
                }
                if !got.is_empty() || reached {
                    break;
                }
            }
            let Some(t) = self.tab_mut() else { return };
            let Some(Ok(lines)) = &mut t.logs else { return };
            let older: Vec<String> = got.lines().map(str::to_owned).collect();
            t.more = !older.is_empty() && !reached && lines.len() + older.len() < logs::KEEP;
            match t.first.checked_sub(older.len()) {
                Some(first) => t.first = first,
                // Out of numbers below: every line takes a new one.
                None => {
                    t.first += lines.len();
                    t.full = None;
                }
            }
            lines.splice(0..0, older);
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
                    Ok(c) if c.is_empty() => return self.notice = Some(format!("{} has no contexts: is it a kubeconfig file?", files::short(&profile.target))),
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
                let done = ["Saved ", "Removed ", "Logged in again", "Redeployed ", "Scaled ", "Rolled out "].iter().any(|d| n.starts_with(d));
                parts.push(Node::text(n.clone(), if done { TextStyle::Muted } else { TextStyle::Error }));
            }
        }

        /// The servers to pick from, like Portix's SSH profiles.
        fn pick(&self) -> Node {
            // The page is titled Kubernetes already. The form opens in a panel at
            // the right, as Portix's own profile form does; the list stays put.
            let mut parts = Vec::new();
            if self.form.is_none() {
                self.notice(&mut parts);
            }
            parts.push(Node::row(vec![Node::Button { id: "new".into(), label: "New connection".into(), primary: false }]));
            let mut cards = vec![Card { id: "local".into(), title: profiles::LOCAL.into(), subtitle: "Your kubeconfig".into(), badge: "Local".into() }];
            cards.extend(self.servers.iter().map(|(id, name, group)| Card { id: format!("ssh:{id}"), title: name.clone(), subtitle: group.clone(), badge: "SSH".into() }));
            cards.extend(self.profiles.iter().map(|p| Card {
                id: format!("conn:{}", p.name),
                title: p.name.clone(),
                // The file's name or Rancher's address: which one it is, at a glance.
                subtitle: match p.kind {
                    Kind::File => files::short(&p.target).to_owned(),
                    Kind::Rancher => p.target.trim_start_matches("https://").trim_end_matches('/').to_owned(),
                },
                badge: match p.kind {
                    Kind::File => "Kubeconfig".into(),
                    Kind::Rancher => "Rancher".into(),
                },
            }));
            parts.push(Node::Cards { id: "servers".into(), cards, search: Some("Search servers".into()) });
            if self.servers.is_empty() {
                parts.push(Node::text("To use kubectl on a server, open its SSH profile, then Advanced, and tick “Kubernetes may run its commands here”.", TextStyle::Muted));
            }
            match &self.form {
                Some(form) => Node::Aside { id: "new-panel".into(), main: parts, side: vec![self.form(form)], open: true, toggle: Some("new-panel".into()), tip: Some("New connection".into()), icon: None },
                None => Node::column(parts),
            }
        }

        /// A connection that failed: how far it got, and what to do.
        fn failed(&self, steps: &[Step]) -> Node {
            let name = self.dialing_name();
            let mut parts = Vec::new();
            self.notice(&mut parts);
            parts.push(Node::text(format!("Connecting to {name}"), TextStyle::Title));
            parts.push(Node::Steps { steps: steps.to_vec(), next: None });
            let why = steps.iter().find(|s| s.state == StepState::Failed).map(|s| s.detail.clone()).unwrap_or_default();
            if self.saved_profile().is_some_and(|p| p.kind == Kind::Rancher) && sources::expired(&why) {
                parts.push(Node::Empty { title: "The Rancher login has expired".into(), text: "Type the password again to get a new token.".into() });
                parts.push(Node::Form { id: "relogin".into(), fields: vec![Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true, ..Default::default() }], submit: "Log in again".into(), inline: false, change: None });
            }
            let mut buttons = vec![Node::Button { id: "retry".into(), label: "Try again".into(), primary: true }, Node::Button { id: "back".into(), label: "Back to servers".into(), primary: false }];
            if self.saved_profile().is_some() {
                buttons.push(Node::Button { id: "remove".into(), label: "Remove connection".into(), primary: false });
            }
            parts.push(Node::row(buttons));
            Node::column(parts)
        }

        /// The column at the left: back, the context and namespace, the sections.
        fn side(&self) -> Vec<Node> {
            let name = self.cl.target.as_ref().map(Target::name).unwrap_or_default();
            let mut namespaces = vec![ALL.to_owned()];
            namespaces.extend(self.cl.namespaces.iter().cloned());
            let mut parts = vec![
                Node::row(vec![Node::Button { id: "back".into(), label: "← Servers".into(), primary: false }, Node::Button { id: "refresh".into(), label: "Refresh".into(), primary: false }]),
                Node::text(name, TextStyle::Title),
                Node::Select { id: "context".into(), label: "Context".into(), options: self.cl.contexts.iter().map(|c| c.name.clone()).collect(), selected: self.cl.context.clone(), colors: vec![], search: false, note: String::new(), actions: vec![] },
                Node::Select { id: "namespace".into(), label: "Namespace".into(), options: namespaces, selected: self.cl.namespace.clone(), colors: vec![], search: false, note: String::new(), actions: vec![] },
                Node::Nav { id: "nav".into(), groups: resources::nav(), selected: Some(self.cl.section.clone()) },
            ];
            if self.saved_profile().is_some() {
                parts.push(Node::Button { id: "remove".into(), label: "Remove connection".into(), primary: false });
            }
            parts
        }

        /// The new-connection form, as a card: the kind as two tiles, then a
        /// kubeconfig file or a Rancher login, in the panel at the right.
        /// Escape or × leaves it.
        fn form(&self, form: &NewForm) -> Node {
            let name = Field { name: "name".into(), label: "Name".into(), placeholder: "prod".into(), ..Default::default() };
            let tile = |kind: Kind, icon: &str, text: &str| {
                let on = form.kind == kind;
                boxed(
                    Style {
                        direction: Direction::Row,
                        gap: 10.,
                        padding_x: 12.,
                        padding_y: 10.,
                        grow: true,
                        radius: 8.,
                        border: Some(if on { Token::Accent } else { Token::Border }),
                        background: on.then_some(Token::Selected),
                        hover: (!on).then_some(Hover { background: Some(Token::SurfaceCard), text_color: None }),
                        ..Default::default()
                    },
                    vec![
                        Node::Icon { name: icon.into(), color: Some(if on { Token::Accent } else { Token::Muted }), size: Some(18.) },
                        boxed(Style { gap: 2., grow: true, ..Default::default() }, vec![label(kind.label(), Style { bold: true, text_size: Some(TextSize::Sm), ..Default::default() }), muted(text)]),
                    ],
                )
                .clicked("kind", kind.label())
            };
            let mut body = vec![
                boxed(
                    Style { direction: Direction::Row, gap: 12., justify: Some(Place::Between), align: Some(Place::Start), ..Default::default() },
                    vec![
                        boxed(
                            Style { gap: 4., grow: true, ..Default::default() },
                            vec![
                                label("New connection", Style { bold: true, text_size: Some(TextSize::Base), ..Default::default() }),
                                muted("A cluster you reach with a kubeconfig file or a Rancher login."),
                            ],
                        ),
                        boxed(Style { padding_x: 4., padding_y: 4., radius: 6., hover: Some(Hover { background: Some(Token::SurfaceCard), text_color: None }), ..Default::default() }, vec![Node::Icon { name: "close".into(), color: Some(Token::Muted), size: Some(16.) }])
                            .clicked("cancel", "")
                            .tipped("Cancel"),
                    ],
                ),
                boxed(
                    Style { gap: 6., ..Default::default() },
                    vec![
                        heading("Type"),
                        boxed(Style { direction: Direction::Row, gap: 8., ..Default::default() }, vec![tile(Kind::File, "description", "A file on this computer"), tile(Kind::Rancher, "cloud", "A Rancher user's login")]),
                    ],
                ),
            ];
            match form.kind {
                Kind::File => {
                    let chosen = form.file.as_deref().map(files::short);
                    let picker = boxed(
                        Style {
                            direction: Direction::Row,
                            gap: 12.,
                            padding_x: 12.,
                            padding_y: 12.,
                            align: Some(Place::Center),
                            radius: 8.,
                            border: Some(Token::Border),
                            hover: Some(Hover { background: Some(Token::SurfaceCard), text_color: None }),
                            ..Default::default()
                        },
                        vec![
                            Node::Icon { name: "description".into(), color: Some(if chosen.is_some() { Token::Accent } else { Token::Muted }), size: Some(20.) },
                            boxed(
                                Style { gap: 2., grow: true, ..Default::default() },
                                vec![
                                    label(chosen.unwrap_or("Choose a kubeconfig file"), Style { bold: chosen.is_some(), text_size: Some(TextSize::Sm), ..Default::default() }),
                                    muted("Portix keeps where it is, not a copy."),
                                ],
                            ),
                            label(if chosen.is_some() { "Change" } else { "Browse\u{2026}" }, Style { text_color: Some(Token::Accent), text_size: Some(TextSize::Sm), ..Default::default() }),
                        ],
                    )
                    .clicked("pick-file", "")
                    .picking();
                    body.push(boxed(Style { gap: 6., ..Default::default() }, vec![heading("Kubeconfig"), picker]));
                    body.push(Node::Form { id: "new-file".into(), fields: vec![name], submit: "Save".into(), inline: false, change: None });
                }
                Kind::Rancher => {
                    body.push(muted("The password is sent to Rancher once and not kept; the token Rancher returns is kept on this computer, readable by you only, until you remove the connection."));
                    body.push(Node::Form {
                        id: "new-rancher".into(),
                        fields: vec![
                            name,
                            Field { name: "url".into(), label: "Rancher address".into(), placeholder: "https://rancher.example.com".into(), ..Default::default() },
                            Field { name: "user".into(), label: "Username".into(), ..Default::default() },
                            Field { name: "password".into(), label: "Password".into(), secret: true, ..Default::default() },
                        ],
                        submit: "Save".into(),
                        inline: false,
                        change: None,
                    });
                }
            }
            // Why Save did not work, under it.
            self.notice(&mut body);
            Node::Box {
                style: Style { full_width: true, padding_x: 4., padding_y: 4., gap: 20., ..Default::default() },
                children: body,
                click: None,
                value: String::new(),
                copy: None,
                tip: None,
                keys: vec![Key { keys: "escape".into(), event: "cancel".into() }],
                pick: None,
            }
        }

        /// The right side: the section open.
        fn main(&self) -> Vec<Node> {
            let mut parts = Vec::new();
            if self.expired() {
                parts.push(Node::Empty { title: "The Rancher login has expired".into(), text: "Type the password again to get a new token.".into() });
                parts.push(Node::Form { id: "relogin".into(), fields: vec![Field { name: "password".into(), label: "Password".into(), placeholder: String::new(), secret: true, ..Default::default() }], submit: "Log in again".into(), inline: false, change: None });
            }
            match self.cl.section.as_str() {
                OVERVIEW => self.overview_view(&mut parts),
                LOGS => self.logs_view(&mut parts),
                _ if self.cl.deployment.is_some() => self.deployment_view(&mut parts),
                _ => self.listing_view(&mut parts),
            }
            // What was just done goes under the page's rows of buttons, never
            // above them: buttons that jump down as it shows get the wrong click.
            let mut said = Vec::new();
            self.notice(&mut said);
            if self.rolling_here().is_some() {
                let rolling = "Updating until every pod is new and ready.";
                match said.first_mut() {
                    Some(Node::Text { text, style: TextStyle::Muted }) => *text = format!("{text} {rolling}"),
                    _ => said.push(Node::text(rolling, TextStyle::Muted)),
                }
                said.push(Node::Refresh { event: "rollout".into() });
            }
            let body = parts.iter().position(|n| !matches!(n, Node::Row { .. } | Node::Text { .. } | Node::Confirm { .. })).unwrap_or(parts.len());
            let at = parts[..body].iter().rposition(|n| matches!(n, Node::Row { .. })).map_or(0, |i| i + 1);
            parts.splice(at..at, said);
            parts
        }

        /// A Rancher token that stopped working while browsing.
        fn expired(&self) -> bool {
            let listing = self.cl.listing.as_ref().and_then(|l| l.as_ref().err()).filter(|_| self.cl.section != OVERVIEW && self.cl.section != LOGS);
            let overview = self.cl.overview.iter().flat_map(|(c, _)| c.iter()).filter(|c| c.badge.is_empty()).map(|c| &c.subtitle).filter(|_| self.cl.section == OVERVIEW);
            self.saved_profile().is_some_and(|p| p.kind == Kind::Rancher) && listing.into_iter().chain(overview).any(|e| sources::expired(e))
        }

        fn where_(&self) -> String {
            match self.ns() {
                n if n == ALL => "all namespaces".into(),
                n => n,
            }
        }

        fn overview_view(&self, parts: &mut Vec<Node>) {
            parts.push(Node::text(format!("Overview · {}", self.where_()), TextStyle::Title));
            let Some((cards, warnings)) = &self.cl.overview else { return };
            parts.push(Node::Cards { id: "overview".into(), cards: cards.clone(), search: None });
            match warnings {
                Ok(rows) if rows.is_empty() => parts.push(Node::text("No warning events.", TextStyle::Muted)),
                Ok(rows) => {
                    parts.push(Node::text("Warning events", TextStyle::Title));
                    let mut columns: Vec<String> = ["Message", "Type", "Object", "Reason", "Count", "Age"].map(String::from).to_vec();
                    if self.ns() == ALL {
                        columns.push("Namespace".into());
                    }
                    parts.push(Node::Table { id: "warnings".into(), columns, rows: rows.clone(), selected: None, search: None, checked: None, copy: false });
                }
                Err(_) => {}
            }
        }

        /// A deployment: its counts, how it rolls out and how many pods it
        /// runs (− and +), a change to confirm, then its containers, where it
        /// is reached, its conditions and pods, or its YAML when asked.
        fn deployment_view(&self, parts: &mut Vec<Node>) {
            let Some(open) = &self.cl.deployment else { return };
            let name = open.id.split_once('/').map_or(open.id.as_str(), |(_, n)| n);
            let stateful = open.kind == "statefulset";
            let back = format!("\u{2190} {}", if stateful { "StatefulSets" } else { "Deployments" });
            let actions = vec![Node::Button { id: "deployment-back".into(), label: back, primary: false }];
            let d = match &open.read {
                Ok(d) => d,
                Err(e) => {
                    parts.push(Node::row(actions));
                    parts.push(Node::text(name, TextStyle::Title));
                    parts.push(Node::text(e.clone(), TextStyle::Error));
                    return;
                }
            };
            parts.push(Node::row(actions));
            // The name, and beside it − and + that scale it at once; only 0 asks first.
            parts.push(Node::row(vec![
                Node::text(d.name.clone(), TextStyle::Title),
                Node::text("Pods", TextStyle::Muted),
                Node::Button { id: "scale-down".into(), label: "\u{2212}".into(), primary: false },
                Node::text(d.replicas.to_string(), TextStyle::Title),
                Node::Button { id: "scale-up".into(), label: "+".into(), primary: false },
            ]));
            if open.ask == Some(0) {
                let text = format!("It runs {} now, and stops serving until it is scaled up again.", pod_count(d.replicas));
                parts.push(Node::Confirm { id: "scale-confirm".into(), title: format!("Scale {} to 0 pods?", d.name), text, confirm: "Scale to 0".into() });
            }
            // How it rolls out, shown on the Conditions tab: the pods table has the counts.
            let mut rollout = vec![d.strategy.clone()];
            let more: &[(&str, &String)] = if stateful { &[("partition", &d.partition), ("pod order", &d.pod_policy), ("service", &d.service)] } else { &[("max surge", &d.surge), ("max unavailable", &d.unavailable)] };
            rollout.extend(more.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {v}")));
            if !d.revision.is_empty() {
                rollout.push(format!("revision {}", d.revision));
            }
            let dash = |t: &str| if t.is_empty() { "\u{2014}".to_owned() } else { t.to_owned() };
            // The rest in tabs, the pods first: one part at a time, not one long page.
            let owned: Vec<Pod> = self.cl.pods.iter().filter(|p| d.owns(p)).cloned().collect();
            let port_count: usize = open.routes.iter().map(|r| r.ports.len()).sum();
            let mut tabs = vec![
                ("pods", format!("Pods ({})", owned.len())),
                ("reached", format!("Reached at ({port_count})")),
                ("containers", format!("Containers ({})", d.containers.len())),
            ];
            if stateful {
                tabs.push(("storage", format!("Storage ({})", d.claims.len())));
            }
            tabs.extend([("conditions", "Conditions".to_owned()), ("yaml", "YAML".to_owned())]);
            parts.push(Node::Tabs { id: "detail-tabs".into(), tabs: tabs.iter().map(|(id, label)| Tab { id: id.to_string(), label: label.clone(), ..Default::default() }).collect(), selected: Some(open.tab.clone()), closable: false, add: None, menu: vec![], find: false, closed: vec![], dirty: vec![] });
            // Details to read and copy: text wraps, a click copies a cell.
            let copy_table = |id: &str, columns: &[&str], rows: Vec<Row>| Node::Table { id: id.into(), columns: columns.iter().map(|c| c.to_string()).collect(), rows, selected: None, search: None, checked: None, copy: true };
            let hint = |text: &str| Node::text(text, TextStyle::Muted);
            match open.tab.as_str() {
                "reached" if open.routes.is_empty() => parts.push(hint("No Service selects these pods, so they are reached only by their own addresses.")),
                "reached" => {
                    parts.push(hint("Each Service port and Ingress rule that reaches these pods; click a cell to copy it."));
                    let rows = open
                        .routes
                        .iter()
                        .flat_map(|r| r.ports.iter().map(move |(at, to, node)| vec![r.what.clone(), r.kind.clone(), at.clone(), to.clone(), dash(node)]))
                        .enumerate()
                        .map(|(i, cells)| Row { id: i.to_string(), cells, status: None })
                        .collect();
                    parts.push(copy_table("routes", &["Name", "Type", "Address", "Goes to", "Node port"], rows));
                }
                "containers" => {
                    parts.push(hint("Click a cell to copy it."));
                    let rows = d.containers.iter().map(|c| Row { id: c.name.clone(), cells: vec![c.name.clone(), c.image.clone(), dash(&c.requests), dash(&c.limits), dash(&c.probes)], status: None }).collect();
                    parts.push(copy_table("containers", &["Name", "Image", "Requests", "Limits", "Probes"], rows));
                    let ports: Vec<Row> = d
                        .containers
                        .iter()
                        .flat_map(|c| c.ports.iter().map(move |p| (c.name.clone(), p.clone())))
                        .enumerate()
                        .map(|(i, (container, port))| {
                            let (name, at) = match port.rsplit_once(' ') {
                                Some((n, at)) => (n.to_owned(), at.to_owned()),
                                None => ("\u{2014}".to_owned(), port),
                            };
                            let (number, protocol) = at.split_once('/').map_or((at.clone(), String::new()), |(n, p)| (n.to_owned(), p.to_owned()));
                            Row { id: i.to_string(), cells: vec![container, name, number, protocol], status: None }
                        })
                        .collect();
                    if !ports.is_empty() {
                        parts.push(Node::text("Ports", TextStyle::Title));
                        parts.push(copy_table("ports", &["Container", "Name", "Port", "Protocol"], ports));
                    }
                }
                "storage" if d.claims.is_empty() => parts.push(hint("Its pods get no volume claims of their own.")),
                "storage" => {
                    parts.push(hint("Each pod gets its own claim from these, named claim-pod, kept when the pod is replaced."));
                    let rows = d.claims.iter().map(|(name, size, class, modes)| Row { id: name.clone(), cells: vec![name.clone(), dash(size), dash(class), dash(modes)], status: None }).collect();
                    parts.push(copy_table("claims", &["Claim", "Size", "Storage class", "Access"], rows));
                }
                "conditions" => {
                    parts.push(hint(&rollout.join(" \u{b7} ")));
                    parts.push(if d.conditions.is_empty() { hint("The cluster reports no conditions yet.") } else { copy_table("conditions", &["Type", "Status", "Reason", "Message"], d.condition_rows()) });
                }
                "yaml" => match &open.yaml {
                    Some(Ok(yaml)) => parts.push(Node::Log { text: yaml.clone(), lines: Vec::new(), columns: Vec::new(), follow: None, older: None }),
                    Some(Err(e)) => parts.push(Node::text(e.clone(), TextStyle::Error)),
                    None => {}
                },
                _ => {
                    parts.push(hint("Click a pod for its log."));
                    let table = resources::pod_table(&owned, now(), false);
                    parts.push(Node::Table { id: "deployment-pods".into(), columns: table.columns, rows: table.rows, selected: None, search: None, checked: None, copy: false });
                }
            }
        }

        fn listing_view(&self, parts: &mut Vec<Node>) {
            let label = resources::label(&self.cl.section);
            let scope = if resources::cluster_wide(&self.cl.section) { "cluster".to_owned() } else { self.where_() };
            match &self.cl.listing {
                None => {}
                Some(Err(e)) => {
                    parts.push(Node::text(label, TextStyle::Title));
                    parts.push(Node::text(e.clone(), TextStyle::Error));
                }
                Some(Ok(t)) if t.rows.is_empty() => parts.push(Node::Empty { title: format!("No {label}"), text: format!("There are none in {scope}.") }),
                Some(Ok(t)) => {
                    let deploys = workload(&self.cl.section).is_some();
                    let hint = match self.cl.section.as_str() {
                        "pods" => " · click a pod for its log",
                        "deployments" | "statefulsets" => " · click one for its page, tick some to redeploy them together",
                        _ => "",
                    };
                    parts.push(Node::row(vec![Node::text(label, TextStyle::Title), Node::text(format!("{} in {scope}{hint}", t.rows.len()), TextStyle::Muted)]));
                    if deploys && !self.cl.checked.is_empty() {
                        let n = self.cl.checked.len();
                        let names: Vec<&str> = self.cl.checked.iter().map(|id| id.split_once('/').map_or(id.as_str(), |(_, n)| n)).collect();
                        parts.push(Node::row(vec![
                            Node::text(format!("{n} selected"), TextStyle::Body),
                            Node::Button { id: "redeploy-checked".into(), label: format!("Redeploy {n}"), primary: true },
                            Node::Button { id: "clear-checked".into(), label: "Clear".into(), primary: false },
                        ]));
                        if self.cl.ask_checked {
                            let (title, text) = match names.as_slice() {
                                [one] => (format!("Redeploy {one}?"), "Its pods are replaced one by one.".to_owned()),
                                _ => (format!("Redeploy {n} {}?", label.to_lowercase()), format!("Their pods are replaced one by one: {}.", names.join(", "))),
                            };
                            parts.push(Node::Confirm { id: "redeploy-confirm".into(), title, text, confirm: "Redeploy".into() });
                        }
                    }
                    parts.push(Node::Table {
                        id: "resources".into(),
                        columns: t.columns.clone(),
                        rows: t.rows.clone(),
                        selected: None,
                        search: Some(format!("Search {label}")),
                        checked: deploys.then(|| self.cl.checked.clone()),
                        copy: false,
                    });
                }
            }
        }

        /// The log tabs, and the open one's log.
        fn logs_view(&self, parts: &mut Vec<Node>) {
            let Some(tab) = self.tab() else { return };
            parts.push(Node::Tabs {
                id: "tabs".into(),
                tabs: self.cl.tabs.iter().map(|t| Tab { id: t.id.to_string(), label: t.label(), ..Default::default() }).collect(),
                selected: Some(tab.id.to_string()),
                closable: true,
                add: Some("New tab".into()),
                menu: vec![],
                find: false,
                closed: vec![],
                dirty: vec![],
            });
            let pod = tab.pod.as_ref().and_then(|n| self.cl.pods.iter().find(|p| &p.name == n && p.namespace == tab.namespace));
            match (&tab.pod, pod) {
                (Some(_), Some(pod)) => {
                    let age = pod.row(now()).cells.get(4).cloned().unwrap_or_default();
                    let status = match pod.severity() {
                        Status::Ok => TextStyle::Muted,
                        _ => TextStyle::Error,
                    };
                    // The tab already names the pod; this says how it is.
                    parts.push(Node::text(format!("{} · ready {} · {} restarts · {age} old · {}", pod.status, pod.ready, pod.restarts, tab.namespace), status));
                }
                _ => {}
            }
            let mut pods = vec![ALL_PODS.to_owned()];
            pods.extend(self.cl.pods.iter().filter(|p| p.namespace == tab.namespace).map(|p| p.name.clone()));
            let mut controls = vec![Node::Select { id: "log-namespace".into(), label: "Namespace".into(), options: self.cl.namespaces.clone(), selected: Some(tab.namespace.clone()), colors: vec![], search: false, note: String::new(), actions: vec![] }];
            controls.push(Node::Select { id: "pod".into(), label: "Pod".into(), options: pods, selected: Some(tab.pod.clone().unwrap_or_else(|| ALL_PODS.into())), colors: vec![], search: false, note: String::new(), actions: vec![] });
            if tab.pod.is_some() {
                controls.push(Node::Select { id: "container".into(), label: "Container".into(), options: tab.containers.clone(), selected: tab.container.clone(), colors: vec![], search: false, note: String::new(), actions: vec![] });
            }
            let range = tab.window == logs::ABSOLUTE;
            controls.push(Node::TimeRange {
                id: "range".into(),
                ranges: logs::WINDOWS.iter().map(|w| w.to_string()).collect(),
                selected: (!range).then(|| tab.window.clone()),
                from: tab.from.clone().unwrap_or_default(),
                to: tab.to.clone().unwrap_or_default(),
            });
            // A range has an end: there is nothing new to follow.
            if !range {
                controls.push(Node::Button { id: "live".into(), label: if tab.live { "Live: on".into() } else { "Live: off".into() }, primary: tab.live });
            }
            parts.push(Node::row(controls));
            let shown = tab.logs.as_ref().and_then(|l| l.as_ref().ok()).map_or(0, Vec::len);
            if range && shown >= logs::KEEP && logs::range_end(tab.to.as_deref(), now()).is_some() {
                parts.push(Node::text(format!("Showing the first {} lines from the start. Pick a later start to see more.", logs::KEEP), TextStyle::Muted));
            } else if let (false, Some(Ok(lines))) = (range, &tab.logs)
                && let Some(note) = logs::reach_note(lines, &tab.window, tab.more, now())
            {
                parts.push(Node::text(note, TextStyle::Muted));
            }
            parts.push(match &tab.logs {
                None => Node::text("Pick a time range.", TextStyle::Muted),
                Some(Ok(lines)) if lines.is_empty() && !tab.live => Node::Empty { title: "No log lines".into(), text: "Nothing was written in this time. Pick a longer time, or turn Live on to wait for new lines.".into() },
                Some(Ok(lines)) => Node::Log { text: String::new(), lines: logs::shown(lines, tab.first, tab.full), columns: ["Timestamp", "Status", "Pod", "Message"].map(String::from).to_vec(), follow: tab.live.then(|| "tick".into()), older: (tab.more && shown < logs::KEEP).then(|| "older".into()) },
                Some(Err(e)) => Node::text(e.clone(), TextStyle::Error),
            });
        }

        /// The screen, beside the hotbar once a cluster is in it.
        fn view(&self) -> Node {
            let screen = if self.cl.target.is_none() {
                self.pick()
            } else if let Some(d) = &self.cl.dialing {
                self.connecting(d)
            } else if let Some(steps) = &self.cl.steps {
                self.failed(steps)
            } else {
                Node::Split { side: self.side(), main: self.main(), toggle: None, icon: None }
            };
            if self.tiles.is_empty() {
                return screen;
            }
            let alert = |id: &str| if self.on.as_deref() == Some(id) { error_of(&self.cl) } else { self.parked.get(id).and_then(|c| c.alert.clone()) };
            Node::Hotbar { id: "clusters".into(), items: hotbar::items(&self.tiles, alert), selected: self.on.clone(), add: true, main: Box::new(screen) }
        }
    }

    const ALL_PODS: &str = "All pods";

    fn now() -> i64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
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
                if id != "tick" && id != "dial" && id != "rollout" {
                    s.notice = None;
                }
                match id.as_str() {
                    "servers" => match s.target_of(&value) {
                        Some(t) => s.connect(t),
                        None => s.list(),
                    },
                    "back" => s.list(),
                    "dial" => s.dial(),
                    "rollout" => s.rollout_tick(),
                    "retry" if !s.cl.contexts.is_empty() => {
                        s.load_section();
                        if s.cl.section == LOGS {
                            s.cl.relist = true;
                            s.load_logs();
                        }
                    }
                    "retry" => {
                        if let Some(t) = s.cl.target.clone() {
                            let want = s.cl.context.clone();
                            s.connect_to(t, want.as_deref());
                        }
                    }
                    "refresh" => {
                        s.load_namespaces();
                        if let Some((kind, id)) = s.cl.deployment.as_ref().map(|o| (o.kind, o.id.clone())) {
                            s.cl.pods_of.clear();
                            s.cl.pods_seen.clear();
                            s.open_deployment(kind, &id);
                            return;
                        }
                        s.load_section();
                        if s.cl.section == LOGS {
                            s.cl.relist = true;
                            s.load_logs();
                        }
                    }
                    "new" => s.form = Some(NewForm { kind: Kind::File, file: None }),
                    // Dragging the panel shut leaves the form, as × does.
                    "cancel" => s.form = None,
                    "new-panel" if value == "shut" => s.form = None,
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
                    "context" => s.switch_context(value),
                    "clusters" => match hotbar::event(&value) {
                        Some(hotbar::Event::Open(id)) => s.open_cluster(&id),
                        Some(hotbar::Event::Remove(id)) => s.remove_tile(&id),
                        Some(hotbar::Event::Move(id, to)) => hotbar::moved(&mut s.tiles, &id, to),
                        Some(hotbar::Event::Add) => s.list(),
                        None => {}
                    },
                    // A namespace narrows the section; in the logs, the open tab reads it.
                    "namespace" => {
                        s.cl.namespace = Some(value);
                        s.cl.deployment = None;
                        s.cl.checked.clear();
                        s.cl.ask_checked = false;
                        if s.cl.section == LOGS {
                            let ns = s.log_ns();
                            s.show_all(ns);
                        } else {
                            s.show_section();
                        }
                    }
                    "nav" | "overview" => s.open_section(&value),
                    "log-namespace" => s.show_all(value),
                    "resources" if s.cl.section == "pods" => s.open_pod(&value, true),
                    "resources" if workload(&s.cl.section).is_some() => {
                        if let Some(kind) = workload(&s.cl.section) {
                            s.open_deployment(kind, &value);
                        }
                    }
                    "deployment-pods" => s.open_pod(&value, true),
                    "deployment-back" => {
                        s.cl.deployment = None;
                        s.show_section();
                    }
                    // The YAML is read when its tab opens.
                    "detail-tabs" => {
                        let yaml = match s.cl.deployment.as_ref().and_then(|o| Some(o.kind).zip(o.id.split_once('/'))) {
                            Some((kind, (ns, name))) if value == "yaml" => Some(s.one_deployment(kind, ns, name, "yaml")),
                            _ => None,
                        };
                        if let Some(o) = &mut s.cl.deployment {
                            o.tab = value;
                            o.yaml = yaml;
                        }
                    }
                    "scale-confirm" if value == "yes" => s.change_deployment(),
                    "scale-confirm" => {
                        if let Some(o) = &mut s.cl.deployment {
                            o.ask = None;
                        }
                    }
                    // One pod more or less, sent at once; 0 waits for the dialog.
                    "scale-down" | "scale-up" => {
                        let now = s.cl.deployment.as_ref().and_then(|o| o.read.as_ref().ok()).map(|d| d.replicas);
                        let want = now.map(|n| if id == "scale-up" { (n + 1).min(100) } else { n.saturating_sub(1) });
                        if let (Some(o), Some(want)) = (&mut s.cl.deployment, want.filter(|w| Some(*w) != now)) {
                            o.ask = Some(want);
                            if want > 0 {
                                s.change_deployment();
                            }
                        }
                    }
                    // A tick toggles one deployment; the heading's, all or none.
                    "resources-check" if workload(&s.cl.section).is_some() => {
                        let all: Vec<String> = s.cl.listing.as_ref().and_then(|l| l.as_ref().ok()).map(|t| t.rows.iter().map(|r| r.id.clone()).collect()).unwrap_or_default();
                        if value.is_empty() {
                            s.cl.checked = if s.cl.checked.len() == all.len() { Vec::new() } else { all };
                        } else if let Some(at) = s.cl.checked.iter().position(|c| *c == value) {
                            s.cl.checked.remove(at);
                        } else if all.contains(&value) {
                            s.cl.checked.push(value);
                        }
                        s.cl.ask_checked = false;
                    }
                    "redeploy-checked" => s.cl.ask_checked = !s.cl.checked.is_empty(),
                    "clear-checked" => {
                        s.cl.checked.clear();
                        s.cl.ask_checked = false;
                    }
                    "redeploy-confirm" if value == "yes" && s.cl.ask_checked => s.redeploy_checked(),
                    "redeploy-confirm" => s.cl.ask_checked = false,
                    "pod" => {
                        let ns = s.tab().map(|t| t.namespace.clone()).unwrap_or_default();
                        if value == ALL_PODS { s.show_all(ns) } else { s.open_pod(&format!("{ns}/{value}"), false) }
                    }
                    "tabs" => s.select_tab(&value),
                    "tabs-close" => s.close_tab(&value),
                    "tabs-add" => s.add_tab(),
                    "container" => {
                        if let Some(t) = s.tab_mut() {
                            t.container = Some(value);
                        }
                        s.load_logs();
                    }
                    // A quick range by its name, or an absolute one as {"from", "to"}.
                    "range" if logs::WINDOWS.contains(&value.as_str()) => {
                        if let Some(t) = s.tab_mut() {
                            t.window = value;
                        }
                        s.load_logs();
                    }
                    "range" => match (logs::checked_time(&field(&value, "from")), logs::checked_time(&field(&value, "to"))) {
                        (Some(from), Some(to)) if logs::utc_secs(&to) > logs::utc_secs(&from) => {
                            if let Some(t) = s.tab_mut() {
                                t.window = logs::ABSOLUTE.into();
                                t.live = false;
                                t.from = Some(from);
                                t.to = Some(to);
                            }
                            s.load_logs();
                        }
                        (Some(_), Some(_)) => s.notice = Some("The end must be after the start.".into()),
                        _ => s.notice = Some("Pick the start and end on the calendar.".into()),
                    },
                    // Show more or Copy line send the line whole; Show less cuts it again.
                    open if open.starts_with("line:") => {
                        if let (Some(t), Ok(n)) = (s.tab_mut(), open["line:".len()..].parse()) {
                            t.full = if value == "less" { None } else { Some(n) };
                        }
                    }
                    "live" => {
                        if let Some(t) = s.tab_mut() {
                            t.live = !t.live;
                        }
                    }
                    "older" => s.load_older(),
                    "tick" if s.cl.section == LOGS && s.tab().is_some_and(|t| t.live) => s.follow(),
                    _ => {}
                }
            })
        }
    }

    export_extension!(Kubernetes);
}
