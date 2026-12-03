//! Where contexts come from besides the default kubeconfig: kubectl on a
//! server reached with the system's `ssh`, and clusters behind a Rancher
//! login. Plain functions, tested natively.

use serde_json::Value;

/// The storage keys.
pub const SSH_KEY: &str = "ssh-servers";
pub const RANCHER_KEY: &str = "rancher-files";

/// What Portix's `?` pattern accepts, so the extension can say why before
/// trying: one plain word, not an option. Over ssh, every argument reaches
/// the server's shell, so nothing else is sent.
pub fn safe_word(a: &str) -> bool {
    !a.is_empty() && a.len() <= 253 && !a.starts_with('-') && a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '@' | '/' | '='))
}

/// `ssh` runs without asking anything (keys and ssh-agent only), gives up
/// after 10 s, and runs kubectl with `args` on `host`.
pub fn ssh_args(host: &str, args: &[&str]) -> Vec<String> {
    ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host, "--", "kubectl"].iter().chain(args).map(|a| a.to_string()).collect()
}

/// How a server reads on screen: an alias from ~/.ssh/config as it is, but
/// never a user name or an address, which anyone looking could read.
pub fn ssh_label(host: &str, index: usize) -> String {
    let address = host.contains('@') || host.contains(':') || host.chars().all(|c| c.is_ascii_digit() || c == '.') || host.contains('.');
    if address { format!("SSH server {}", index + 1) } else { host.to_owned() }
}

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
/// Rancher's own download has. `server` and `token` are already checked.
pub fn kubeconfig(server: &str, name: &str, token: &str) -> String {
    let name = plain(name);
    format!(
        "apiVersion: v1\nkind: Config\nclusters:\n- name: \"{name}\"\n  cluster:\n    server: \"{server}\"\nusers:\n- name: \"portix-rancher\"\n  user:\n    token: \"{token}\"\ncontexts:\n- name: \"{name}\"\n  context:\n    cluster: \"{name}\"\n    user: \"portix-rancher\"\ncurrent-context: \"{name}\"\n",
        token = token.trim()
    )
}

/// The private file a cluster's kubeconfig goes in.
pub fn file_name(cluster_id: &str) -> String {
    format!("rancher-{}.yaml", plain(cluster_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_words_go_over_ssh() {
        assert!(safe_word("kind-rancher-cluster") && safe_word("deploy@web-1") && safe_word("arn:aws:eks:eu-west-1:1:cluster/prod"));
        for bad in ["-oProxyCommand=sh", "a;b", "$(id)", "a b", "`x`", "a'b", ""] {
            assert!(!safe_word(bad), "{bad:?}");
        }
        assert_eq!(ssh_args("myserver", &["config", "current-context"]), ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "myserver", "--", "kubectl", "config", "current-context"]);
    }

    #[test]
    fn servers_never_show_a_user_or_an_address() {
        assert_eq!(ssh_label("prod-bastion", 0), "prod-bastion");
        assert_eq!(ssh_label("deploy@prod-bastion", 0), "SSH server 1");
        assert_eq!(ssh_label("10.0.0.5", 1), "SSH server 2");
        assert_eq!(ssh_label("web.example.com", 2), "SSH server 3");
    }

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
    }
}
