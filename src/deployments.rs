//! One deployment or statefulset, read for its detail page: how many pods
//! it wants and has, what it runs, its conditions, and which pods are its own.

use portix_extension::ui::{Row, Status};
use serde_json::Value;

use crate::pods::{Pod, text};

#[derive(Clone, Debug, PartialEq)]
pub struct Deployment {
    /// Deployment or StatefulSet.
    pub kind: String,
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
    /// Each container, as the containers table shows it.
    pub containers: Vec<Container>,
    /// The labels its pods are made with: what a Service selects.
    pub pod_labels: Vec<(String, String)>,
    /// How a rolling update goes: max surge and max unavailable, if set.
    pub surge: String,
    pub unavailable: String,
    /// The rollout number, from `deployment.kubernetes.io/revision`.
    pub revision: String,
    /// The labels its pods carry: `spec.selector.matchLabels`.
    pub selector: Vec<(String, String)>,
    /// Available, Progressing…: (type, status, reason, message).
    pub conditions: Vec<(String, String, String, String)>,
    /// A statefulset's: the Service naming its pods, Parallel or OrderedReady,
    /// the ordinal below which pods keep the old version, and each volume
    /// claim its pods get: (name, size, storage class, access modes).
    pub service: String,
    pub pod_policy: String,
    pub partition: String,
    pub claims: Vec<(String, String, String, String)>,
    /// Its last change is done: every pod is of the newest version and ready,
    /// and no old one is left.
    pub settled: bool,
}

/// A container of the pod template, in words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Container {
    pub name: String,
    pub image: String,
    /// `8080/TCP`, or `http 8080/TCP` with its name.
    pub ports: Vec<String>,
    /// `cpu 100m · memory 128Mi`.
    pub requests: String,
    pub limits: String,
    /// `ready: GET /health :8080 · live: TCP :8080`.
    pub probes: String,
}

fn container(c: &Value) -> Container {
    let amounts = |v: &Value| v.as_object().map(|m| m.iter().map(|(k, v)| format!("{k} {}", v.as_str().map_or_else(|| v.to_string(), str::to_owned))).collect::<Vec<_>>().join(" · ")).unwrap_or_default();
    let probe = |label: &str, p: &Value| -> Option<String> {
        if p.is_null() {
            return None;
        }
        let port = |v: &Value| v.as_u64().map_or_else(|| v.as_str().unwrap_or_default().to_owned(), |n| n.to_string());
        let how = if !p["httpGet"].is_null() {
            format!("GET {} :{}", p["httpGet"]["path"].as_str().unwrap_or("/"), port(&p["httpGet"]["port"]))
        } else if !p["tcpSocket"].is_null() {
            format!("TCP :{}", port(&p["tcpSocket"]["port"]))
        } else if !p["grpc"].is_null() {
            format!("gRPC :{}", port(&p["grpc"]["port"]))
        } else {
            "command".into()
        };
        Some(format!("{label}: {how}"))
    };
    Container {
        name: text(c, &["name"]),
        image: text(c, &["image"]),
        ports: c["ports"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .map(|p| {
                        let at = format!("{}/{}", p["containerPort"].as_u64().unwrap_or(0), p["protocol"].as_str().unwrap_or("TCP"));
                        match p["name"].as_str() {
                            Some(n) => format!("{n} {at}"),
                            None => at,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default(),
        requests: amounts(&c["resources"]["requests"]),
        limits: amounts(&c["resources"]["limits"]),
        probes: [probe("ready", &c["readinessProbe"]), probe("live", &c["livenessProbe"]), probe("start", &c["startupProbe"])].into_iter().flatten().collect::<Vec<_>>().join(" · "),
    }
}

/// `kubectl get deployment|statefulset NAME -o json` into a deployment.
pub fn parse(body: &str) -> Result<Deployment, String> {
    let d: Value = serde_json::from_str(body).map_err(|e| format!("The cluster answered something unexpected: {e}"))?;
    let n = |path: &[&str]| path.iter().fold(&d, |v, k| &v[k]).as_u64().unwrap_or(0);
    let pairs = |v: &Value| v.as_object().map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect()).unwrap_or_default();
    // A deployment's `strategy` is a statefulset's `updateStrategy`.
    let strategy = if d["spec"]["strategy"].is_null() { &d["spec"]["updateStrategy"] } else { &d["spec"]["strategy"] };
    let (replicas, updated, ready) = (n(&["spec", "replicas"]), n(&["status", "updatedReplicas"]), n(&["status", "readyReplicas"]));
    let kept_old = strategy["rollingUpdate"]["partition"].as_u64().unwrap_or(0);
    let settled = n(&["status", "observedGeneration"]) >= n(&["metadata", "generation"])
        && n(&["status", "replicas"]) == replicas
        && updated + kept_old >= replicas
        && ready == replicas
        && n(&["status", "availableReplicas"]) == replicas;
    Ok(Deployment {
        settled,
        kind: text(&d, &["kind"]),
        name: text(&d, &["metadata", "name"]),
        namespace: text(&d, &["metadata", "namespace"]),
        created: text(&d, &["metadata", "creationTimestamp"]),
        replicas: n(&["spec", "replicas"]),
        ready: n(&["status", "readyReplicas"]),
        updated: n(&["status", "updatedReplicas"]),
        available: n(&["status", "availableReplicas"]),
        strategy: text(strategy, &["type"]),
        images: d["spec"]["template"]["spec"]["containers"].as_array().map(|cs| cs.iter().map(|c| (text(c, &["name"]), text(c, &["image"]))).collect()).unwrap_or_default(),
        containers: d["spec"]["template"]["spec"]["containers"].as_array().map(|cs| cs.iter().map(container).collect()).unwrap_or_default(),
        pod_labels: pairs(&d["spec"]["template"]["metadata"]["labels"]),
        surge: value_text(&strategy["rollingUpdate"]["maxSurge"]),
        unavailable: value_text(&strategy["rollingUpdate"]["maxUnavailable"]),
        revision: Some(text(&d, &["metadata", "annotations", "deployment.kubernetes.io/revision"])).filter(|r| !r.is_empty()).unwrap_or_else(|| text(&d, &["status", "updateRevision"])),
        selector: pairs(&d["spec"]["selector"]["matchLabels"]),
        conditions: d["status"]["conditions"]
            .as_array()
            .map(|cs| cs.iter().map(|c| (text(c, &["type"]), text(c, &["status"]), text(c, &["reason"]), text(c, &["message"]))).collect())
            .unwrap_or_default(),
        service: text(&d, &["spec", "serviceName"]),
        pod_policy: text(&d, &["spec", "podManagementPolicy"]),
        partition: value_text(&strategy["rollingUpdate"]["partition"]),
        claims: d["spec"]["volumeClaimTemplates"]
            .as_array()
            .map(|cs| {
                cs.iter()
                    .map(|c| {
                        let modes = c["spec"]["accessModes"].as_array().map(|m| m.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                        (text(c, &["metadata", "name"]), text(c, &["spec", "resources", "requests", "storage"]), text(c, &["spec", "storageClassName"]), modes)
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// A number or text value as text; nothing for null.
fn value_text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.as_u64().map(|n| n.to_string()).unwrap_or_default(), str::to_owned)
}

/// Where a deployment's pods are reached: a Service that selects them, or
/// an Ingress rule that sends to such a Service.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// `Service web` or `Ingress shop`.
    pub what: String,
    /// ClusterIP, NodePort, LoadBalancer, or the host for an ingress.
    pub kind: String,
    /// The cluster IP or the load balancer's address, or `https://host/path`.
    pub address: String,
    /// One per port: (`10.0.0.5:80`, where it goes `8080/TCP`, its node port).
    /// An ingress has one: (its URL, `service:port`, nothing).
    pub ports: Vec<(String, String, String)>,
}

/// The Services (a ServiceList body) that select pods with `labels`, and
/// the Ingress rules (an IngressList body) that send to them.
pub fn routes(labels: &[(String, String)], services: &str, ingresses: &str) -> Vec<Route> {
    let list = |body: &str| serde_json::from_str::<Value>(body).ok().and_then(|v| v["items"].as_array().cloned()).unwrap_or_default();
    let mut out = Vec::new();
    let mut names = Vec::new();
    for s in list(services) {
        let selector = s["spec"]["selector"].as_object().cloned().unwrap_or_default();
        if selector.is_empty() || !selector.iter().all(|(k, v)| labels.iter().any(|(lk, lv)| lk == k && Some(lv.as_str()) == v.as_str())) {
            continue;
        }
        let name = text(&s, &["metadata", "name"]);
        let kind = text(&s, &["spec", "type"]);
        let lb: Vec<String> = s["status"]["loadBalancer"]["ingress"].as_array().map(|a| a.iter().map(|i| i["ip"].as_str().or(i["hostname"].as_str()).unwrap_or_default().to_owned()).collect()).unwrap_or_default();
        let address = if lb.is_empty() { text(&s, &["spec", "clusterIP"]) } else { lb.join(", ") };
        let host = address.split(", ").next().unwrap_or_default().to_owned();
        let ports = s["spec"]["ports"]
            .as_array()
            .map(|ps| {
                ps.iter()
                    .map(|p| {
                        let at = format!("{host}:{}", p["port"].as_u64().unwrap_or(0));
                        let to = format!("{}/{}", value_text(&p["targetPort"]), p["protocol"].as_str().unwrap_or("TCP"));
                        (at, to, p["nodePort"].as_u64().map(|n| n.to_string()).unwrap_or_default())
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.push(Route { what: format!("Service {name}"), kind, address, ports });
        names.push(name);
    }
    for i in list(ingresses) {
        let name = text(&i, &["metadata", "name"]);
        let tls = i["spec"]["tls"].as_array().is_some_and(|t| !t.is_empty());
        for rule in i["spec"]["rules"].as_array().cloned().unwrap_or_default() {
            let host = rule["host"].as_str().unwrap_or("*").to_owned();
            for path in rule["http"]["paths"].as_array().cloned().unwrap_or_default() {
                let svc = text(&path, &["backend", "service", "name"]);
                if !names.contains(&svc) {
                    continue;
                }
                let port = &path["backend"]["service"]["port"];
                let port = port["number"].as_u64().map_or_else(|| port["name"].as_str().unwrap_or_default().to_owned(), |n| n.to_string());
                let url = format!("{}://{host}{}", if tls { "https" } else { "http" }, path["path"].as_str().unwrap_or("/"));
                out.push(Route { what: format!("Ingress {name}"), kind: "Ingress".into(), address: url.clone(), ports: vec![(url, format!("{svc}:{port}"), String::new())] });
            }
        }
    }
    out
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
    fn a_rollout_is_done_once_every_pod_is_new_and_ready() {
        let at = |generation: u64, seen: u64, total: u64, updated: u64, ready: u64| {
            format!(r#"{{"metadata":{{"name":"shop","generation":{generation}}},"spec":{{"replicas":3}},
                "status":{{"observedGeneration":{seen},"replicas":{total},"updatedReplicas":{updated},"readyReplicas":{ready},"availableReplicas":{ready}}}}}"#)
        };
        assert!(parse(&at(2, 2, 3, 3, 3)).unwrap().settled);
        assert!(!parse(&at(3, 2, 3, 3, 3)).unwrap().settled, "the restart is not seen by the cluster yet");
        assert!(!parse(&at(3, 3, 4, 1, 3)).unwrap().settled, "old pods still run beside a new one");
        assert!(!parse(&at(3, 3, 4, 3, 3)).unwrap().settled, "an old pod is still going away");
        assert!(!parse(&at(3, 3, 3, 3, 2)).unwrap().settled, "a new pod is not ready yet");
        // A statefulset with a partition keeps the pods below it old, by design.
        let db = r#"{"kind":"StatefulSet","metadata":{"generation":2},"spec":{"replicas":3,"updateStrategy":{"type":"RollingUpdate","rollingUpdate":{"partition":1}}},
            "status":{"observedGeneration":2,"replicas":3,"updatedReplicas":2,"readyReplicas":3,"availableReplicas":3}}"#;
        assert!(parse(db).unwrap().settled);
        assert!(!parse(SHOP).unwrap().settled);
    }

    #[test]
    fn a_statefulset_reads_its_update_strategy_service_and_claims() {
        let d = parse(r#"{"kind":"StatefulSet","metadata":{"name":"db","namespace":"default"},
            "spec":{"replicas":3,"serviceName":"db","podManagementPolicy":"OrderedReady","selector":{"matchLabels":{"app":"db"}},
              "updateStrategy":{"type":"RollingUpdate","rollingUpdate":{"partition":1}},
              "volumeClaimTemplates":[{"metadata":{"name":"data"},"spec":{"accessModes":["ReadWriteOnce"],"storageClassName":"fast","resources":{"requests":{"storage":"10Gi"}}}}],
              "template":{"spec":{"containers":[{"name":"pg","image":"postgres:16"}]}}},
            "status":{"readyReplicas":3,"updatedReplicas":2,"availableReplicas":3,"updateRevision":"db-7b9c"}}"#).unwrap();
        assert_eq!((d.kind.as_str(), d.strategy.as_str(), d.partition.as_str(), d.revision.as_str()), ("StatefulSet", "RollingUpdate", "1", "db-7b9c"));
        assert_eq!((d.service.as_str(), d.pod_policy.as_str()), ("db", "OrderedReady"));
        assert_eq!(d.claims, [("data".into(), "10Gi".into(), "fast".into(), "ReadWriteOnce".into())]);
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
    fn containers_read_their_ports_resources_and_probes() {
        let c: Value = serde_json::from_str(r#"{"name":"web","image":"shop:1.2","ports":[{"name":"http","containerPort":8080,"protocol":"TCP"},{"containerPort":9090}],
            "resources":{"requests":{"cpu":"100m","memory":"128Mi"},"limits":{"memory":"256Mi"}},
            "readinessProbe":{"httpGet":{"path":"/health","port":8080}},"livenessProbe":{"tcpSocket":{"port":"http"}}}"#).unwrap();
        let c = container(&c);
        assert_eq!(c.ports, ["http 8080/TCP", "9090/TCP"]);
        assert_eq!((c.requests.as_str(), c.limits.as_str()), ("cpu 100m · memory 128Mi", "memory 256Mi"));
        assert_eq!(c.probes, "ready: GET /health :8080 · live: TCP :http");
    }

    #[test]
    fn routes_are_the_services_selecting_its_pods_and_ingresses_to_them() {
        let labels = vec![("app".to_owned(), "shop".to_owned()), ("tier".to_owned(), "web".to_owned())];
        let services = r#"{"items":[
            {"metadata":{"name":"shop"},"spec":{"type":"NodePort","clusterIP":"10.0.0.5","selector":{"app":"shop"},"ports":[{"port":80,"targetPort":8080,"protocol":"TCP","nodePort":30080}]}},
            {"metadata":{"name":"cart"},"spec":{"type":"ClusterIP","clusterIP":"10.0.0.6","selector":{"app":"cart"},"ports":[{"port":80,"targetPort":"http"}]}},
            {"metadata":{"name":"lb"},"spec":{"type":"LoadBalancer","selector":{"tier":"web"},"ports":[{"port":443,"targetPort":8443}]},"status":{"loadBalancer":{"ingress":[{"ip":"34.1.2.3"}]}}}]}"#;
        let ingresses = r#"{"items":[{"metadata":{"name":"shop"},"spec":{"tls":[{}],"rules":[{"host":"shop.example.com","http":{"paths":[
            {"path":"/","backend":{"service":{"name":"shop","port":{"number":80}}}},
            {"path":"/cart","backend":{"service":{"name":"cart","port":{"number":80}}}}]}}]}}]}"#;
        let r = routes(&labels, services, ingresses);
        assert_eq!(r.iter().map(|r| r.what.as_str()).collect::<Vec<_>>(), ["Service shop", "Service lb", "Ingress shop"]);
        let port = |a: &str, b: &str, c: &str| (a.to_owned(), b.to_owned(), c.to_owned());
        assert_eq!(r[0].ports, [port("10.0.0.5:80", "8080/TCP", "30080")]);
        assert_eq!(r[1].ports, [port("34.1.2.3:443", "8443/TCP", "")]);
        assert_eq!(r[2].ports, [port("https://shop.example.com/", "shop:80", "")]);
        assert!(routes(&labels, "nope", "").is_empty());
    }
}
