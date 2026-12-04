//! Paths of kubeconfig files: which ones can be kept, and how they show.

/// A path the dialog gave back that can be kept: one line, not empty.
pub fn usable(path: &str) -> bool {
    !path.trim().is_empty() && !path.contains(['\n', '\r'])
}

/// The file's name only: the full path would show the home folder's name.
pub fn short(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_show_only_the_file_name() {
        assert!(usable("/Users/me/.kube/prod.yaml") && !usable(" ") && !usable("a\nb"));
        assert_eq!(short("/Users/me/.kube/prod.yaml"), "prod.yaml");
        assert_eq!(short(r"C:\Users\me\prod.yaml"), "prod.yaml");
    }
}
