//! Saved connections, listed like Portix's SSH profiles: a name the user
//! picks and where the cluster is. Only the name is ever shown; the file
//! path, host or Rancher address stays in storage.

use serde::{Deserialize, Serialize};

pub const KEY: &str = "connections";

/// The default kubeconfig (`~/.kube/config` or $KUBECONFIG), always listed first.
pub const LOCAL: &str = "This computer";

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub kind: Kind,
    /// The kubeconfig path, the SSH host, or the Rancher address.
    pub target: String,
    /// Rancher: the private kubeconfig written for each cluster.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Rancher and SSH: the user name. Never shown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// SSH: the port; 0 is 22.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub port: u16,
    /// SSH: a private key file on this computer.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// SSH: the name of the password in the keychain.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub secret: String,
}

fn is_zero(n: &u16) -> bool {
    *n == 0
}

/// The keychain name for a connection's password: readable, and different
/// for every connection name (a hash keeps "a b" and "a-b" apart).
pub fn secret_name(name: &str) -> String {
    let readable: String = name.chars().take(24).map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    let hash = name.bytes().fold(0x811c9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x01000193));
    format!("ssh-{readable}-{hash:08x}")
}

/// The SSH port typed in a form: empty is 22.
pub fn port(input: &str) -> Result<u16, String> {
    match input.trim() {
        "" => Ok(22),
        p => p.parse::<u16>().ok().filter(|n| *n > 0).ok_or_else(|| "The port is a number from 1 to 65535.".into()),
    }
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
            Profile { name: "prod".into(), kind: Kind::Ssh, target: "10.0.0.5".into(), files: vec![], user: "deploy".into(), port: 2222, key: String::new(), secret: secret_name("prod") },
            Profile { name: "rancher".into(), kind: Kind::Rancher, target: "https://r.example.com".into(), files: vec!["/x/rancher-c-1.yaml".into()], user: "admin".into(), port: 0, key: String::new(), secret: String::new() },
        ];
        assert_eq!(parse(&store(&p)), p);
        assert!(parse("").is_empty() && parse("not json").is_empty());
        assert_eq!(Kind::from_label("SSH server"), Some(Kind::Ssh));
        assert_eq!(parse(r#"[{"name":"a","kind":"ssh","target":"h"}]"#)[0].port, 0, "older entries still read");
    }

    #[test]
    fn secret_names_and_ports() {
        assert!(secret_name("Prod EU").starts_with("ssh-prod-eu-"));
        assert_ne!(secret_name("a b"), secret_name("a-b"));
        assert!(secret_name(&"é".repeat(40)).len() <= 64 && secret_name("x").chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert_eq!(port(""), Ok(22));
        assert_eq!(port(" 2222 "), Ok(2222));
        assert!(port("0").is_err() && port("ssh").is_err() && port("70000").is_err());
    }

    #[test]
    fn names_are_checked() {
        let p = vec![Profile { name: "prod".into(), kind: Kind::File, target: "/k".into(), files: vec![], user: String::new(), port: 0, key: String::new(), secret: String::new() }];
        assert_eq!(check_name("  staging ", &p).unwrap(), "staging");
        for bad in ["", "  ", "PROD", "this computer", &"x".repeat(41)] {
            assert!(check_name(bad, &p).is_err(), "{bad:?}");
        }
    }
}
