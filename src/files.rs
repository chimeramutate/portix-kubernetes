//! The kubeconfig files the user added, kept in Portix's storage as one path
//! per line, and how their contexts are named in the Context list.

/// The storage key.
pub const KEY: &str = "kubeconfig-files";

pub fn parse(stored: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for line in stored.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !files.iter().any(|f| f == line) {
            files.push(line.to_owned());
        }
    }
    files
}

pub fn store(files: &[String]) -> String {
    files.join("\n")
}

/// A path the dialog gave back that can go in the list: one line, not empty.
pub fn usable(path: &str) -> bool {
    !path.trim().is_empty() && !path.contains(['\n', '\r'])
}

/// The file's name only: the full path would show the home folder's name.
pub fn short(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// How a context reads in the list: its name, and the file it comes from
/// when that is not the default kubeconfig.
pub fn label(context: &str, file: Option<&str>) -> String {
    match file {
        Some(f) => format!("{context} ({})", short(f)),
        None => context.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_round_trip_without_duplicates() {
        let files = parse("/Users/a/.kube/rancher.yaml\n\n/Users/a/.kube/rancher.yaml\n/tmp/k3s.yaml\n");
        assert_eq!(files, ["/Users/a/.kube/rancher.yaml", "/tmp/k3s.yaml"]);
        assert_eq!(parse(&store(&files)), files);
        assert!(parse("").is_empty());
    }

    #[test]
    fn labels_show_the_file_name_only() {
        assert_eq!(label("prod", Some("/Users/alice/.kube/rancher.yaml")), "prod (rancher.yaml)");
        assert_eq!(label("prod", Some(r"C:\Users\alice\k3s.yaml")), "prod (k3s.yaml)");
        assert_eq!(label("minikube", None), "minikube");
        assert!(usable("/tmp/a.yaml") && !usable("") && !usable("/tmp/a\nb"));
    }
}
