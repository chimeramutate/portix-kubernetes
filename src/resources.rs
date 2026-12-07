//! The cluster browser's sections, as a cluster browser like Lens shows
//! them: which kubectl call lists each kind, and its table.

use portix_extension::ui::{NavGroup, NavItem, Row, Status};
use serde_json::Value;

use crate::pods::{self, Pod, age, text};

/// The namespace choice for every namespace at once.
pub const ALL: &str = "All namespaces";

pub const OVERVIEW: &str = "overview";
pub const LOGS: &str = "logs";
pub const SECRETS: &str = "secrets";

/// The sections, in groups, by the kind kubectl lists for them.
pub const NAV: [(&str, &[(&str, &str)]); 6] = [
    ("Cluster", &[(OVERVIEW, "Overview"), ("nodes", "Nodes"), ("namespaces", "Namespaces"), ("events", "Events")]),
    ("Workloads", &[("pods", "Pods"), ("deployments", "Deployments"), ("statefulsets", "StatefulSets"), ("daemonsets", "DaemonSets"), ("jobs", "Jobs"), ("cronjobs", "CronJobs")]),
    ("Network", &[("services", "Services"), ("ingresses", "Ingresses"), ("horizontalpodautoscalers", "HPAs")]),
    ("Config", &[("configmaps", "ConfigMaps"), (SECRETS, "Secrets")]),
    ("Storage", &[("persistentvolumeclaims", "PVCs"), ("persistentvolumes", "PVs")]),
    ("", &[(LOGS, "Logs")]),
];

pub fn nav() -> Vec<NavGroup> {
    NAV.iter()
        .map(|(label, items)| NavGroup { label: label.to_string(), items: items.iter().map(|(id, label)| NavItem { id: id.to_string(), label: label.to_string() }).collect() })
        .collect()
}

pub fn label(section: &str) -> &'static str {
    NAV.iter().flat_map(|(_, items)| items.iter()).find(|(id, _)| *id == section).map_or("Overview", |(_, l)| l)
}

pub fn known(section: &str) -> bool {
    NAV.iter().flat_map(|(_, items)| items.iter()).any(|(id, _)| *id == section)
}

/// Kinds that belong to the cluster, not to a namespace.
pub fn cluster_wide(kind: &str) -> bool {
    matches!(kind, "nodes" | "namespaces" | "persistentvolumes")
}

/// Secrets are listed by name, type and age only: their values never reach the extension.
pub const SECRET_COLUMNS: &str = "custom-columns=NAMESPACE:.metadata.namespace,NAME:.metadata.name,TYPE:.type,CREATED:.metadata.creationTimestamp";

/// kubectl's arguments after `--context <name>` to list `kind` in `namespace`
/// (or every namespace with [`ALL`]).
pub fn args(kind: &str, namespace: &str) -> Vec<String> {
    let output: &[&str] = if kind == SECRETS { &["-o", SECRET_COLUMNS, "--no-headers"] } else { &["-o", "json"] };
    let mut a: Vec<&str> = Vec::new();
    if cluster_wide(kind) {
        a.extend(["get", kind]);
    } else if namespace == ALL {
        a.extend(["get", kind, "--all-namespaces"]);
    } else {
        a.extend(["--namespace", namespace, "get", kind]);
    }
    a.extend(output);
    a.into_iter().map(str::to_owned).collect()
}

#[derive(Clone)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

/// The table of a kind from kubectl's answer; with every namespace, a
/// Namespace column comes last, so the status stays second.
pub fn table(kind: &str, body: &str, now: i64, all: bool) -> Result<Table, String> {
    if kind == "pods" {
        return pods::parse_pods(body).map(|p| pod_table(&p, now, all));
    }
    let all = all && !cluster_wide(kind);
    let mut items: Vec<(String, String, Vec<String>, Option<Status>, String)> = if kind == SECRETS {
        body.lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let [ns, name, kind, created] = f[..] else { return None };
                Some((ns.to_owned(), name.to_owned(), vec![name.to_owned(), kind.to_owned(), age(created, now)], None, created.to_owned()))
            })
            .collect()
    } else {
        let v: Value = serde_json::from_str(body).map_err(|e| format!("The cluster answered something unexpected: {e}"))?;
        let list = v["items"].as_array().ok_or("The cluster's answer has no list.")?;
        list.iter()
            .map(|i| {
                let (cells, status) = cells(kind, i, now);
                let when = if kind == "events" { event_time(i) } else { String::new() };
                (text(i, &["metadata", "namespace"]), text(i, &["metadata", "name"]), cells, status, when)
            })
            .collect()
    };
    // Events newest first; the rest by namespace and name.
    if kind == "events" {
        items.sort_by(|a, b| b.4.cmp(&a.4));
    } else {
        items.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    }
    let mut columns: Vec<String> = columns(kind).iter().map(|c| c.to_string()).collect();
    if all {
        columns.push("Namespace".into());
    }
    let rows = items
        .into_iter()
        .map(|(ns, name, mut cells, status, _)| {
            if all {
                cells.push(ns.clone());
            }
            Row { id: if ns.is_empty() { name } else { format!("{ns}/{name}") }, cells, status }
        })
        .collect();
    Ok(Table { columns, rows })
}

/// Pods, each row's id `namespace/name`, which opens its log.
pub fn pod_table(pods: &[Pod], now: i64, all: bool) -> Table {
    let mut columns: Vec<String> = ["Name", "Status", "Ready", "Restarts", "Age", "Node"].map(String::from).to_vec();
    if all {
        columns.push("Namespace".into());
    }
    let rows = pods
        .iter()
        .map(|p| {
            let mut row = p.row(now);
            if all {
                row.cells.push(p.namespace.clone());
            }
            Row { id: format!("{}/{}", p.namespace, p.name), ..row }
        })
        .collect();
    Table { columns, rows }
}

fn columns(kind: &str) -> &'static [&'static str] {
    match kind {
        "nodes" => &["Name", "Status", "Internal IP", "Roles", "Version", "Age"],
        "namespaces" => &["Name", "Status", "Age"],
        "events" => &["Message", "Type", "Object", "Reason", "Count", "Age"],
        "deployments" => &["Name", "Ready", "Up to date", "Available", "Age"],
        "statefulsets" => &["Name", "Ready", "Age"],
        "daemonsets" => &["Name", "Ready", "Up to date", "Available", "Age"],
        "jobs" => &["Name", "Status", "Completions", "Age"],
        "cronjobs" => &["Name", "Schedule", "Suspended", "Active", "Last run", "Age"],
        "services" => &["Name", "Type", "Ports", "Age"],
        "ingresses" => &["Name", "Class", "Rules", "Age"],
        "horizontalpodautoscalers" => &["Name", "Target", "Replicas", "Min", "Max", "Age"],
        "configmaps" => &["Name", "Keys", "Age"],
        SECRETS => &["Name", "Type", "Age"],
        "persistentvolumeclaims" => &["Name", "Status", "Capacity", "Storage class", "Age"],
        "persistentvolumes" => &["Name", "Status", "Capacity", "Claim", "Reclaim", "Age"],
        _ => &["Name", "Age"],
    }
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// `ready/wanted`, fine when they match.
fn ready(ready: i64, wanted: i64) -> (String, Option<Status>) {
    (format!("{ready}/{wanted}"), Some(if ready >= wanted { Status::Ok } else { Status::Warning }))
}

fn event_time(e: &Value) -> String {
    ["lastTimestamp", "eventTime"].iter().map(|k| e[k].as_str().unwrap_or_default()).find(|t| !t.is_empty()).map_or_else(|| text(e, &["metadata", "creationTimestamp"]), str::to_owned)
}

/// A row's cells after the name, and how it reads at a glance.
fn cells(kind: &str, i: &Value, now: i64) -> (Vec<String>, Option<Status>) {
    let name = text(i, &["metadata", "name"]);
    let created = age(&text(i, &["metadata", "creationTimestamp"]), now);
    let (spec, status) = (&i["spec"], &i["status"]);
    let (cells, state): (Vec<String>, Option<Status>) = match kind {
        "nodes" => {
            let ok = status["conditions"].as_array().into_iter().flatten().any(|c| c["type"] == "Ready" && c["status"] == "True");
            let mut roles: Vec<&str> = i["metadata"]["labels"].as_object().into_iter().flatten().filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/")).collect();
            roles.sort();
            let roles = if roles.is_empty() { "-".to_owned() } else { roles.join(", ") };
            let ip = status["addresses"].as_array().into_iter().flatten().find(|a| a["type"] == "InternalIP").and_then(|a| a["address"].as_str()).unwrap_or("-").to_owned();
            (vec![name, (if ok { "Ready" } else { "NotReady" }).into(), ip, roles, text(status, &["nodeInfo", "kubeletVersion"]), created], Some(if ok { Status::Ok } else { Status::Error }))
        }
        "namespaces" => {
            let phase = text(status, &["phase"]);
            let s = if phase == "Active" { Status::Ok } else { Status::Warning };
            (vec![name, phase, created], Some(s))
        }
        "events" => {
            let kind = text(i, &["type"]);
            let object = format!("{}/{}", text(i, &["involvedObject", "kind"]), text(i, &["involvedObject", "name"]));
            let count = i["count"].as_i64().unwrap_or(1).to_string();
            let s = if kind == "Warning" { Status::Warning } else { Status::Neutral };
            (vec![text(i, &["message"]).replace('\n', " "), kind, object, text(i, &["reason"]), count, age(&event_time(i), now)], Some(s))
        }
        "deployments" | "statefulsets" => {
            let (r, s) = ready(int(&status["readyReplicas"]), spec["replicas"].as_i64().unwrap_or(1));
            if kind == "statefulsets" {
                (vec![name, r, created], s)
            } else {
                (vec![name, r, int(&status["updatedReplicas"]).to_string(), int(&status["availableReplicas"]).to_string(), created], s)
            }
        }
        "daemonsets" => {
            let (r, s) = ready(int(&status["numberReady"]), int(&status["desiredNumberScheduled"]));
            (vec![name, r, int(&status["updatedNumberScheduled"]).to_string(), int(&status["numberAvailable"]).to_string(), created], s)
        }
        "jobs" => {
            let done = |t: &str| status["conditions"].as_array().into_iter().flatten().any(|c| c["type"] == t && c["status"] == "True");
            let (word, s) = if done("Failed") {
                ("Failed", Status::Error)
            } else if done("Complete") {
                ("Complete", Status::Ok)
            } else {
                ("Running", Status::Warning)
            };
            (vec![name, word.into(), format!("{}/{}", int(&status["succeeded"]), spec["completions"].as_i64().unwrap_or(1)), created], Some(s))
        }
        "cronjobs" => {
            let suspended = spec["suspend"].as_bool().unwrap_or(false);
            let last = status["lastScheduleTime"].as_str().map_or("-".to_owned(), |t| age(t, now));
            let active = status["active"].as_array().map_or(0, Vec::len).to_string();
            (vec![name, text(spec, &["schedule"]), (if suspended { "Yes" } else { "No" }).into(), active, last, created], None)
        }
        "services" => {
            let ports: Vec<String> = spec["ports"].as_array().into_iter().flatten().map(|p| format!("{}/{}", int(&p["port"]), p["protocol"].as_str().unwrap_or("TCP"))).collect();
            (vec![name, text(spec, &["type"]), if ports.is_empty() { "-".into() } else { ports.join(", ") }, created], None)
        }
        "ingresses" => {
            let class = spec["ingressClassName"].as_str().unwrap_or("-").to_owned();
            (vec![name, class, spec["rules"].as_array().map_or(0, Vec::len).to_string(), created], None)
        }
        "horizontalpodautoscalers" => {
            let target = format!("{}/{}", text(spec, &["scaleTargetRef", "kind"]), text(spec, &["scaleTargetRef", "name"]));
            let (cur, max) = (int(&status["currentReplicas"]), int(&spec["maxReplicas"]));
            let s = if cur >= max { Status::Warning } else { Status::Ok };
            (vec![name, target, cur.to_string(), spec["minReplicas"].as_i64().unwrap_or(1).to_string(), max.to_string(), created], Some(s))
        }
        "configmaps" => {
            let keys = i["data"].as_object().map_or(0, |m| m.len()) + i["binaryData"].as_object().map_or(0, |m| m.len());
            (vec![name, keys.to_string(), created], None)
        }
        "persistentvolumeclaims" | "persistentvolumes" => {
            let phase = text(status, &["phase"]);
            let s = match phase.as_str() {
                "Bound" | "Available" => Status::Ok,
                "Pending" | "Released" => Status::Warning,
                _ => Status::Error,
            };
            if kind == "persistentvolumes" {
                let claim = match text(spec, &["claimRef", "name"]) {
                    c if c.is_empty() => "-".into(),
                    c => format!("{}/{c}", text(spec, &["claimRef", "namespace"])),
                };
                (vec![name, phase, text(spec, &["capacity", "storage"]), claim, text(spec, &["persistentVolumeReclaimPolicy"]), created], Some(s))
            } else {
                (vec![name, phase, text(status, &["capacity", "storage"]), spec["storageClassName"].as_str().unwrap_or("-").to_owned(), created], Some(s))
            }
        }
        _ => (vec![name, created], None),
    };
    (cells, state)
}

/// The overview's numbers: nodes ready, pods by how they are doing, warnings.
pub fn counts(rows: &[Row]) -> (usize, usize, usize) {
    let of = |s: Status| rows.iter().filter(|r| r.status == Some(s)).count();
    (of(Status::Ok) + of(Status::Neutral), of(Status::Warning), of(Status::Error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_asks_kubectl_in_the_right_scope() {
        assert_eq!(args("deployments", "web"), ["--namespace", "web", "get", "deployments", "-o", "json"]);
        assert_eq!(args("deployments", ALL), ["get", "deployments", "--all-namespaces", "-o", "json"]);
        assert_eq!(args("nodes", "web"), ["get", "nodes", "-o", "json"]);
        assert_eq!(args(SECRETS, "web"), ["--namespace", "web", "get", "secrets", "-o", SECRET_COLUMNS, "--no-headers"]);
        assert!(NAV.iter().flat_map(|(_, i)| i.iter()).all(|(id, _)| matches!(*id, OVERVIEW | LOGS | SECRETS) || !columns(id).is_empty()));
        assert!(known("pods") && !known("pods;rm") && label("horizontalpodautoscalers") == "HPAs");
    }

    #[test]
    fn tables_read_like_a_cluster_browser() {
        let now = 1_764_806_400; // 2025-12-04T00:00:00Z
        let deps = r#"{"items":[{"metadata":{"name":"web","namespace":"shop","creationTimestamp":"2025-12-03T00:00:00Z"},"spec":{"replicas":3},"status":{"readyReplicas":1,"updatedReplicas":3,"availableReplicas":1}},
            {"metadata":{"name":"api","namespace":"shop","creationTimestamp":"2025-12-03T23:00:00Z"},"spec":{"replicas":2},"status":{"readyReplicas":2,"updatedReplicas":2,"availableReplicas":2}}]}"#;
        let t = table("deployments", deps, now, true).unwrap();
        assert_eq!(t.columns.last().unwrap(), "Namespace");
        assert_eq!(t.rows[0].id, "shop/api");
        assert_eq!(t.rows[1].cells, ["web", "1/3", "3", "1", "1d", "shop"]);
        assert_eq!((t.rows[0].status, t.rows[1].status), (Some(Status::Ok), Some(Status::Warning)));

        let nodes = r#"{"items":[{"metadata":{"name":"n1","labels":{"node-role.kubernetes.io/control-plane":""},"creationTimestamp":"2025-12-01T00:00:00Z"},"status":{"conditions":[{"type":"Ready","status":"False"}],"addresses":[{"type":"Hostname","address":"n1"},{"type":"InternalIP","address":"10.0.0.11"}],"nodeInfo":{"kubeletVersion":"v1.30.4"}}},
            {"metadata":{"name":"n2","creationTimestamp":"2025-12-01T00:00:00Z"},"status":{"conditions":[{"type":"Ready","status":"True"}],"nodeInfo":{"kubeletVersion":"v1.30.4"}}}]}"#;
        let t = table("nodes", nodes, now, true).unwrap();
        assert_eq!(t.rows[0].cells, ["n1", "NotReady", "10.0.0.11", "control-plane", "v1.30.4", "3d"]);
        assert_eq!(t.rows[1].cells[2], "-", "a node that reports no address");
        assert_eq!((t.rows[0].status, t.columns.len()), (Some(Status::Error), 6), "nodes have no namespace column");

        let events = r#"{"items":[{"metadata":{"name":"e1","namespace":"shop"},"type":"Normal","reason":"Pulled","message":"ok","involvedObject":{"kind":"Pod","name":"web-1"},"lastTimestamp":"2025-12-03T23:00:00Z"},
            {"metadata":{"name":"e2","namespace":"shop"},"type":"Warning","reason":"BackOff","message":"Back-off\nrestarting","count":5,"involvedObject":{"kind":"Pod","name":"web-1"},"lastTimestamp":"2025-12-03T23:59:00Z"}]}"#;
        let t = table("events", events, now, false).unwrap();
        assert_eq!(t.rows[0].cells, ["Back-off restarting", "Warning", "Pod/web-1", "BackOff", "5", "1m"], "newest first, on one line");
        assert_eq!(counts(&t.rows), (1, 1, 0));

        let secrets = "shop   db-pass   Opaque   2025-12-03T00:00:00Z\nshop tls kubernetes.io/tls 2025-12-03T00:00:00Z\n";
        let t = table(SECRETS, secrets, now, false).unwrap();
        assert_eq!(t.rows.iter().map(|r| r.cells.clone()).collect::<Vec<_>>(), [["db-pass", "Opaque", "1d"], ["tls", "kubernetes.io/tls", "1d"]]);
        assert!(table("services", "nope", now, false).is_err());
    }
}
