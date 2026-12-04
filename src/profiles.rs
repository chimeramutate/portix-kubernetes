//! Saved connections, listed like Portix's SSH profiles: a name the user
//! picks and where the cluster is. Only the name is ever shown; the file
//! path, host or Rancher address stays in storage.

use serde::{Deserialize, Serialize};

pub const KEY: &str = "connections";

/// The default kubeconfig (`~/.kube/config` or $KUBECONFIG), always listed first.
pub const LOCAL: &str = "This computer";

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    File,
    Ssh,
    Rancher,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::File, Kind::Ssh, Kind::Rancher];

    pub fn label(self) -> &'static str {
        match self {
            Kind::File => "Kubeconfig file",
            Kind::Ssh => "SSH server",
            Kind::Rancher => "Rancher",
        }
    }

    pub fn from_label(label: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.label() == label)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub kind: Kind,
    /// The kubeconfig path, the SSH host, or the Rancher address.
    pub target: String,
    /// Rancher: the private kubeconfig written for each cluster.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Rancher: the user name, to log in again when the token expires. Never shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
}

pub fn parse(stored: &str) -> Vec<Profile> {
    serde_json::from_str(stored).unwrap_or_default()
}

pub fn store(profiles: &[Profile]) -> String {
    serde_json::to_string(profiles).unwrap_or_default()
}

/// A new connection's name: not empty, short, and not used yet.
pub fn check_name(name: &str, profiles: &[Profile]) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the connection a name, like prod or staging.".into());
    }
    if name.chars().count() > 40 || name.contains(['\n', '\r']) {
        return Err("Keep the name to one line of at most 40 characters.".into());
    }
    if name.eq_ignore_ascii_case(LOCAL) || profiles.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
        return Err(format!("There is already a connection named {name}."));
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_round_trip_and_bad_storage_is_empty() {
        let p = vec![
            Profile { name: "prod".into(), kind: Kind::Ssh, target: "deploy@10.0.0.5".into(), files: vec![], user: String::new() },
            Profile { name: "rancher".into(), kind: Kind::Rancher, target: "https://r.example.com".into(), files: vec!["/x/rancher-c-1.yaml".into()], user: "admin".into() },
        ];
        assert_eq!(parse(&store(&p)), p);
        assert!(parse("").is_empty() && parse("not json").is_empty());
        assert_eq!(Kind::from_label("SSH server"), Some(Kind::Ssh));
    }

    #[test]
    fn names_are_checked() {
        let p = vec![Profile { name: "prod".into(), kind: Kind::File, target: "/k".into(), files: vec![], user: String::new() }];
        assert_eq!(check_name("  staging ", &p).unwrap(), "staging");
        for bad in ["", "  ", "PROD", "this computer", &"x".repeat(41)] {
            assert!(check_name(bad, &p).is_err(), "{bad:?}");
        }
    }
}
