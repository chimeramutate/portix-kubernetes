//! Reading what the cluster API returns into what the view shows: pod rows
//! with a status a person can act on, and namespace names.

use portix_extension::ui::{Row, Status};
use serde_json::Value;

/// One pod as the table shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pod {
    pub name: String,
    pub namespace: String,
    /// The phase, or the reason a container is waiting (CrashLoopBackOff, ImagePullBackOff…).
    pub status: String,
    pub ready: String,
    pub restarts: u64,
    pub created: String,
    pub node: String,
    /// Container names; logs are asked for the first.
    pub containers: Vec<String>,
    /// Its labels, to know which deployment it belongs to.
    pub labels: Vec<(String, String)>,
}

impl Pod {
    /// How the status reads at a glance: broken, starting, done or fine.
    pub fn severity(&self) -> Status {
        match self.status.as_str() {
            "Running" if self.ready.split_once('/').is_some_and(|(a, b)| a == b) => Status::Ok,
            "Succeeded" | "Completed" => Status::Neutral,
            "Pending" | "ContainerCreating" | "PodInitializing" | "Running" | "Terminating" => Status::Warning,
            _ => Status::Error,
        }
    }

    pub fn row(&self, now_unix: i64) -> Row {
        Row {
            id: self.name.clone(),
            cells: vec![
                self.name.clone(),
                self.status.clone(),
                self.ready.clone(),
                self.restarts.to_string(),
                age(&self.created, now_unix),
                self.node.clone(),
            ],
            status: Some(self.severity()),
        }
    }
}

pub fn text(v: &Value, path: &[&str]) -> String {
    path.iter().fold(v, |v, k| &v[k]).as_str().unwrap_or_default().to_owned()
}

/// A PodList body into pods, by name.
pub fn parse_pods(body: &str) -> Result<Vec<Pod>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("The cluster answered something unexpected: {e}"))?;
    let items = v["items"].as_array().ok_or("The cluster's answer has no pod list.")?;
    let mut pods: Vec<Pod> = items
        .iter()
        .map(|p| {
            let containers = p["status"]["containerStatuses"].as_array().cloned().unwrap_or_default();
            let ready = containers.iter().filter(|c| c["ready"].as_bool() == Some(true)).count();
            let restarts = containers.iter().filter_map(|c| c["restartCount"].as_u64()).sum();
            let waiting = containers.iter().find_map(|c| c["state"]["waiting"]["reason"].as_str().map(String::from));
            let terminating = !p["metadata"]["deletionTimestamp"].is_null();
            Pod {
                name: text(p, &["metadata", "name"]),
                namespace: text(p, &["metadata", "namespace"]),
                status: if terminating { "Terminating".into() } else { waiting.unwrap_or_else(|| text(p, &["status", "phase"])) },
                ready: format!("{ready}/{}", containers.len()),
                restarts,
                created: text(p, &["metadata", "creationTimestamp"]),
                node: text(p, &["spec", "nodeName"]),
                containers: p["spec"]["containers"].as_array().map(|cs| cs.iter().map(|c| text(c, &["name"])).collect()).unwrap_or_default(),
                labels: p["metadata"]["labels"].as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect()).unwrap_or_default(),
            }
        })
        .collect();
    pods.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    Ok(pods)
}

/// A NamespaceList body into names, sorted.
pub fn parse_namespaces(body: &str) -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("The cluster answered something unexpected: {e}"))?;
    let mut names: Vec<String> = v["items"].as_array().ok_or("The cluster's answer has no namespace list.")?.iter().map(|n| text(n, &["metadata", "name"])).filter(|n| !n.is_empty()).collect();
    names.sort();
    Ok(names)
}

/// Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `2026-12-02T01:15:00Z` as Unix seconds.
fn unix(rfc3339: &str) -> Option<i64> {
    let b = rfc3339.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| rfc3339.get(r)?.parse::<i64>().ok();
    Some(days_from_civil(n(0..4)?, n(5..7)?, n(8..10)?) * 86400 + n(11..13)? * 3600 + n(14..16)? * 60 + n(17..19)?)
}

/// Age the way kubectl prints it: 45s, 12m, 5h, 3d.
pub fn age(created: &str, now_unix: i64) -> String {
    let Some(t) = unix(created) else { return "-".into() };
    let s = (now_unix - t).max(0);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"items":[
      {"metadata":{"name":"b-worker","creationTimestamp":"2026-12-02T01:15:00Z"},"spec":{"nodeName":"node-a"},
       "status":{"phase":"Running","containerStatuses":[{"ready":false,"restartCount":7,"state":{"waiting":{"reason":"CrashLoopBackOff"}}}]}},
      {"metadata":{"name":"a-web","creationTimestamp":"2026-12-01T10:30:00Z"},"spec":{"nodeName":"node-b"},
       "status":{"phase":"Running","containerStatuses":[{"ready":true,"restartCount":2},{"ready":true,"restartCount":0}]}},
      {"metadata":{"name":"c-job","creationTimestamp":"2026-12-02T02:00:00Z","deletionTimestamp":"2026-12-02T03:00:00Z"},"status":{"phase":"Running"}}
    ]}"#;

    #[test]
    fn pods_read_like_kubectl() {
        let pods = parse_pods(BODY).unwrap();
        assert_eq!(pods.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["a-web", "b-worker", "c-job"]);
        assert_eq!((pods[0].ready.as_str(), pods[0].restarts, pods[0].severity()), ("2/2", 2, Status::Ok));
        assert_eq!((pods[1].status.as_str(), pods[1].severity()), ("CrashLoopBackOff", Status::Error));
        assert_eq!((pods[2].status.as_str(), pods[2].severity()), ("Terminating", Status::Warning));
        let now = unix("2026-12-02T03:15:00Z").unwrap();
        assert_eq!(pods[0].row(now).cells, ["a-web", "Running", "2/2", "2", "16h", "node-b"]);
    }

    #[test]
    fn ages_and_bad_answers() {
        let now = unix("2026-12-02T00:00:00Z").unwrap();
        assert_eq!(age("2026-12-01T23:59:15Z", now), "45s");
        assert_eq!(age("2026-11-29T00:00:00Z", now), "3d");
        assert_eq!(age("yesterday", now), "-");
        assert_eq!(unix("1970-01-01T00:00:00Z"), Some(0));
        assert!(parse_pods("{}").is_err());
        assert!(parse_pods("not json").is_err());
        assert_eq!(parse_namespaces(r#"{"items":[{"metadata":{"name":"kube-system"}},{"metadata":{"name":"default"}}]}"#).unwrap(), ["default", "kube-system"]);
    }
}
