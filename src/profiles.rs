//! Connections the extension keeps itself, beside the SSH profiles the user
//! allows it: a kubeconfig file, or a Rancher login. Only the name is ever
//! shown; the file path and Rancher address stay in storage.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const KEY: &str = "connections";

/// The default kubeconfig (`~/.kube/config` or $KUBECONFIG), always listed first.
pub const LOCAL: &str = "This computer";

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    File,
    Rancher,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::File, Kind::Rancher];

    pub fn label(self) -> &'static str {
        match self {
            Kind::File => "Kubeconfig file",
            Kind::Rancher => "Rancher",
        }
    }

    pub fn from_label(label: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.label() == label)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub kind: Kind,
    /// The kubeconfig path, or the Rancher address.
    pub target: String,
    /// Rancher: the private kubeconfig written for each cluster.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Rancher: the user name, to log in again. Never shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
}

/// The saved connections; one that cannot be read (an older kind) is left out.
pub fn parse(stored: &str) -> Vec<Profile> {
    let list: Vec<Value> = serde_json::from_str(stored).unwrap_or_default();
    list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect()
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
            Profile { name: "dev".into(), kind: Kind::File, target: "/k/dev.yaml".into(), ..Profile::default() },
            Profile { name: "rancher".into(), kind: Kind::Rancher, target: "https://r.example.com".into(), files: vec!["/x/rancher-c-1.yaml".into()], user: "admin".into() },
        ];
        assert_eq!(parse(&store(&p)), p);
        assert!(parse("").is_empty() && parse("not json").is_empty());
        assert_eq!(Kind::from_label("Rancher"), Some(Kind::Rancher));
        let older = r#"[{"name":"a","kind":"ssh","target":"h"},{"name":"b","kind":"file","target":"/k"}]"#;
        assert_eq!(parse(older).iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["b"], "an older kind is skipped, not the whole list");
    }

    #[test]
    fn names_are_checked() {
        let p = vec![Profile { name: "prod".into(), kind: Kind::File, target: "/k".into(), ..Profile::default() }];
        assert_eq!(check_name("  staging ", &p).unwrap(), "staging");
        for bad in ["", "  ", "PROD", "this computer", &"x".repeat(41)] {
            assert!(check_name(bad, &p).is_err(), "{bad:?}");
        }
    }
}
