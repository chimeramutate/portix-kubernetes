//! One deployment, read for its detail page: how many pods it wants and
//! has, what it runs, its conditions, and which pods are its own.

use portix_extension::ui::{Row, Status};
use serde_json::Value;

use crate::pods::{Pod, text};

#[derive(Clone, Debug, PartialEq)]
pub struct Deployment {
    pub name: String,
    pub namespace: String,
    pub created: String,
    /// Pods wanted, and how many are ready, up to date and available.
    pub replicas: u64,
    pub ready: u64,
    pub updated: u64,
    pub available: u64,
    /// RollingUpdate or Recreate.
    pub strategy: String,
    /// Each container: (name, image).
    pub images: Vec<(String, String)>,
    /// The labels its pods carry: `spec.selector.matchLabels`.
    pub selector: Vec<(String, String)>,
    /// Available, Progressing…: (type, status, reason, message).
    pub conditions: Vec<(String, String, String, String)>,
}

/// `kubectl get deployment NAME -o json` into a deployment.
pub fn parse(body: &str) -> Result<Deployment, String> {
    let d: Value = serde_json::from_str(body).map_err(|e| format!("The cluster answered something unexpected: {e}"))?;
    let n = |path: &[&str]| path.iter().fold(&d, |v, k| &v[k]).as_u64().unwrap_or(0);
    let pairs = |v: &Value| v.as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect()).unwrap_or_default();
    Ok(Deployment {
        name: text(&d, &["metadata", "name"]),
        namespace: text(&d, &["metadata", "namespace"]),
        created: text(&d, &["metadata", "creationTimestamp"]),
        replicas: n(&["spec", "replicas"]),
        ready: n(&["status", "readyReplicas"]),
        updated: n(&["status", "updatedReplicas"]),
        available: n(&["status", "availableReplicas"]),
        strategy: text(&d, &["spec", "strategy", "type"]),
        images: d["spec"]["template"]["spec"]["containers"].as_array().map(|cs| cs.iter().map(|c| (text(c, &["name"]), text(c, &["image"]))).collect()).unwrap_or_default(),
        selector: pairs(&d["spec"]["selector"]["matchLabels"]),
        conditions: d["status"]["conditions"]
            .as_array()
            .map(|cs| cs.iter().map(|c| (text(c, &["type"]), text(c, &["status"]), text(c, &["reason"]), text(c, &["message"]))).collect())
            .unwrap_or_default(),
    })
}

impl Deployment {
    /// The pods of its namespace that carry every label it selects.
    pub fn owns(&self, pod: &Pod) -> bool {
        !self.selector.is_empty() && pod.namespace == self.namespace && self.selector.iter().all(|(k, v)| pod.labels.iter().any(|(pk, pv)| pk == k && pv == v))
    }

    /// Each condition as a row, a false one marked.
    pub fn condition_rows(&self) -> Vec<Row> {
        self.conditions
            .iter()
            .map(|(kind, status, reason, message)| Row {
                id: kind.clone(),
                cells: vec![kind.clone(), status.clone(), reason.clone(), message.clone()],
                status: Some(if status == "True" { Status::Ok } else { Status::Warning }),
            })
            .collect()
    }
}

/// What a typed number of pods is, if it is one: 0 to 100.
pub fn replicas(typed: &str) -> Result<u64, String> {
    match typed.trim().parse::<u64>() {
        Ok(n) if n <= 100 => Ok(n),
        _ => Err("Type a number of pods from 0 to 100.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = r#"{"metadata":{"name":"shop","namespace":"default","creationTimestamp":"2026-12-01T00:00:00Z"},
        "spec":{"replicas":3,"strategy":{"type":"RollingUpdate"},"selector":{"matchLabels":{"app":"shop"}},
          "template":{"spec":{"containers":[{"name":"web","image":"shop:1.2"}]}}},
        "status":{"readyReplicas":1,"updatedReplicas":3,"availableReplicas":1,
          "conditions":[{"type":"Available","status":"False","reason":"MinimumReplicasUnavailable","message":"Deployment does not have minimum availability."}]}}"#;

    #[test]
    fn a_deployment_reads_its_counts_images_and_conditions() {
        let d = parse(SHOP).unwrap();
        assert_eq!((d.replicas, d.ready, d.updated, d.available), (3, 1, 3, 1));
        assert_eq!(d.images, [("web".to_owned(), "shop:1.2".to_owned())]);
        assert_eq!(d.strategy, "RollingUpdate");
        let rows = d.condition_rows();
        assert_eq!(rows[0].cells[2], "MinimumReplicasUnavailable");
        assert_eq!(rows[0].status, Some(Status::Warning));
        assert!(parse("nope").is_err());
    }

    #[test]
    fn it_owns_the_pods_with_its_labels_in_its_namespace() {
        let d = parse(SHOP).unwrap();
        let pod = |ns: &str, app: &str| Pod { name: "p".into(), namespace: ns.into(), labels: vec![("app".into(), app.into()), ("x".into(), "y".into())], ..Pod::default() };
        assert!(d.owns(&pod("default", "shop")));
        assert!(!d.owns(&pod("default", "cart")) && !d.owns(&pod("other", "shop")));
        let none = Deployment { selector: vec![], ..d };
        assert!(!none.owns(&pod("default", "shop")), "no selector owns nothing");
    }

    #[test]
    fn a_number_of_pods_is_0_to_100() {
        assert_eq!(replicas(" 5 "), Ok(5));
        assert_eq!(replicas("0"), Ok(0));
        assert!(replicas("101").is_err() && replicas("-1").is_err() && replicas("five").is_err());
    }
}
