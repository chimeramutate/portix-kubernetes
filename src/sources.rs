//! Clusters behind a Rancher login: its address, the login, and a
//! kubeconfig for each cluster. Plain functions, tested natively.

use serde_json::Value;

/// `https://host[:port]`, without a trailing slash: where Rancher answers.
pub fn rancher_url(input: &str) -> Result<String, String> {
    let url = input.trim().trim_end_matches('/');
    let Some(rest) = url.strip_prefix("https://") else { return Err("The Rancher address starts with https://".into()) };
    let ok = !rest.is_empty() && !rest.starts_with(['.', '-']) && rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    if ok { Ok(url.to_owned()) } else { Err("The Rancher address is a host name, like https://rancher.example.com".into()) }
}

/// A Rancher API token: `token-xxxxx:yyyy`, letters, digits and `-:_.`.
pub fn token_ok(token: &str) -> bool {
    let t = token.trim();
    !t.is_empty() && t.len() <= 512 && t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '_' | '.'))
}

/// A name safe inside the kubeconfig and as a file name.
fn plain(s: &str) -> String {
    let p: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
    p.trim_matches(['-', '.']).to_owned()
}

/// A cluster Rancher manages: its id (`c-m-abc12`) and a name for the list.
#[derive(Debug, PartialEq)]
pub struct Cluster {
    pub id: String,
    pub name: String,
}

/// Rancher's `/v3/clusters` answer: the clusters it lets this token see.
pub fn parse_clusters(json: &str) -> Result<Vec<Cluster>, String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "Rancher did not answer with a cluster list.".to_string())?;
    let data = v.get("data").and_then(Value::as_array).ok_or("Rancher did not answer with a cluster list.")?;
    Ok(data
        .iter()
        .filter_map(|c| {
            let id = plain(c.get("id")?.as_str()?);
            let name = plain(c.get("name").and_then(Value::as_str).unwrap_or(&id));
            (!id.is_empty()).then(|| Cluster { name: if name.is_empty() { id.clone() } else { name }, id })
        })
        .collect())
}

/// A kubeconfig for one place behind Rancher, with the token in it, as
/// Rancher's own download has. `server` and `token` are already checked; an
/// empty token is no login, to reach Rancher's login endpoint.
pub fn kubeconfig(server: &str, name: &str, token: &str) -> String {
    let name = plain(name);
    let user = if token.trim().is_empty() { " {}".to_owned() } else { format!("\n    token: \"{}\"", token.trim()) };
    format!(
        "apiVersion: v1\nkind: Config\nclusters:\n- name: \"{name}\"\n  cluster:\n    server: \"{server}\"\nusers:\n- name: \"portix-rancher\"\n  user:{user}\ncontexts:\n- name: \"{name}\"\n  context:\n    cluster: \"{name}\"\n    user: \"portix-rancher\"\ncurrent-context: \"{name}\"\n"
    )
}

/// Where Rancher takes a local user's name and password; extension.toml allows these exact paths.
pub const LOGIN_PATH: &str = "/v3-public/localProviders/local?action=login";
pub const LOGOUT_PATH: &str = "/v3/tokens?action=logout";

/// What the login endpoint is sent: JSON, so any character in the password is kept as typed.
pub fn login_body(user: &str, password: &str) -> String {
    serde_json::json!({ "username": user, "password": password, "responseType": "token", "description": "Portix" }).to_string()
}

/// The token in Rancher's answer to a login.
pub fn login_token(json: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(json).map_err(|_| "Rancher did not answer the login.".to_string())?;
    let token = v.get("token").and_then(Value::as_str).unwrap_or_default();
    if token_ok(token) { Ok(token.to_owned()) } else { Err("Rancher did not return a token.".into()) }
}

/// kubectl's error for a refused login or an expired token, said plainly.
pub fn login_error(e: &str) -> String {
    if e.contains("Unauthorized") || e.contains("401") || e.contains("authentication failed") {
        "Rancher refused the username or password.".into()
    } else {
        e.to_owned()
    }
}

/// Whether kubectl failed because the token is no longer accepted.
pub fn expired(e: &str) -> bool {
    e.contains("Unauthorized") || e.contains("must be logged in") || e.contains("401")
}

/// Whether kubectl failed because the cluster did not answer at all:
/// refused, timed out, or its name not found.
pub fn out_of_reach(e: &str) -> bool {
    ["The connection to the server", "Unable to connect to the server", "connection refused", "i/o timeout", "no such host", "no route to host"].iter().any(|m| e.contains(m))
}

/// The private file a cluster's kubeconfig goes in.
pub fn file_name(cluster_id: &str) -> String {
    format!("rancher-{}.yaml", plain(cluster_id))
}

/// The `gitVersion` under `key` in `kubectl version -o json`, like `v1.31.2`.
pub fn version_of(json: &str, key: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    v.get(key)?.get("gitVersion")?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rancher_address_and_token_are_checked() {
        assert_eq!(rancher_url(" https://rancher.example.com/ ").unwrap(), "https://rancher.example.com");
        assert_eq!(rancher_url("https://10.0.0.5:8443").unwrap(), "https://10.0.0.5:8443");
        assert!(rancher_url("http://rancher.example.com").is_err());
        assert!(rancher_url("https://rancher.example.com/\"x").is_err());
        assert!(token_ok("token-abc12:xyzXYZ0123") && !token_ok("") && !token_ok("a\"b") && !token_ok("a b"));
    }

    #[test]
    fn clusters_and_their_kubeconfig() {
        let json = r#"{"data":[{"id":"c-m-abc12","name":"prod","state":"active"},{"id":"local","name":"local cluster"},{"name":"no id"}]}"#;
        let clusters = parse_clusters(json).unwrap();
        assert_eq!(clusters, [Cluster { id: "c-m-abc12".into(), name: "prod".into() }, Cluster { id: "local".into(), name: "local-cluster".into() }]);
        assert!(parse_clusters("<html>").is_err());
        let k = kubeconfig("https://rancher.example.com/k8s/clusters/c-m-abc12", "prod", "token-a:b");
        assert!(k.contains("server: \"https://rancher.example.com/k8s/clusters/c-m-abc12\"") && k.contains("token: \"token-a:b\"") && k.contains("current-context: \"prod\""));
        assert_eq!(file_name("c-m-abc12"), "rancher-c-m-abc12.yaml");
        assert_eq!(file_name("../x"), "rancher-x.yaml");
        let anon = kubeconfig("https://r.example.com", "login", "");
        assert!(anon.contains("  user: {}") && !anon.contains("token"), "{anon}");
    }

    #[test]
    fn password_login() {
        let body = login_body("admin", "p\"a ss\\w");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((v["username"].as_str(), v["password"].as_str(), v["responseType"].as_str()), (Some("admin"), Some("p\"a ss\\w"), Some("token")));
        assert_eq!(login_token(r#"{"type":"token","token":"token-ab12:XyZ"}"#).unwrap(), "token-ab12:XyZ");
        assert!(login_token(r#"{"type":"error","message":"x"}"#).is_err() && login_token("<html>").is_err());
        assert_eq!(login_error("Error from server (Unauthorized): x"), "Rancher refused the username or password.");
        assert!(expired("error: You must be logged in to the server (Unauthorized)") && !expired("connection refused"));
    }

    #[test]
    fn a_cluster_out_of_reach_is_told_from_other_errors() {
        for e in [
            "The connection to the server 10.20.0.5:6443 was refused - did you specify the right host or port?",
            "Unable to connect to the server: dial tcp 10.0.0.1:443: i/o timeout",
            "Unable to connect to the server: dial tcp: lookup api.example: no such host",
            "Unable to connect to the server: net/http: TLS handshake timeout",
        ] {
            assert!(out_of_reach(e), "{e}");
        }
        for e in ["Error from server (Forbidden): pods is forbidden", "error: You must be logged in to the server (Unauthorized)", "No resources found"] {
            assert!(!out_of_reach(e), "{e}");
        }
    }

    #[test]
    fn versions_from_kubectl() {
        let j = r#"{"clientVersion":{"gitVersion":"v1.31.2"},"serverVersion":{"gitVersion":"v1.30.4+rke2r1"}}"#;
        assert_eq!(version_of(j, "clientVersion").as_deref(), Some("v1.31.2"));
        assert_eq!(version_of(j, "serverVersion").as_deref(), Some("v1.30.4+rke2r1"));
        assert_eq!(version_of("{}", "serverVersion"), None);
        assert_eq!(version_of("not json", "clientVersion"), None);
    }
}
