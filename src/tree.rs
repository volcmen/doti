use std::collections::BTreeMap;
use std::path::Path;

pub struct TreeNode {
    pub name: String,
    pub path: String,
    pub depth: usize,
    pub is_dir: bool,
    pub expanded: bool,
    pub entry_idx: Option<usize>,
}

/// Build a flat, sorted tree from file paths and explicit directory paths.
/// Parent directories of files are created automatically.
/// `extra_dirs` adds directory nodes that may have no files yet (for lazy loading).
pub fn build(files: &[(String, usize)], extra_dirs: &[String]) -> Vec<TreeNode> {
    let mut nodes: BTreeMap<String, TreeNode> = BTreeMap::new();

    // Insert explicit directories and their parents
    for dir_path in extra_dirs {
        insert_dir_chain(&mut nodes, dir_path);
    }

    // Insert parent directories from file paths
    for (path, _) in files {
        let p = Path::new(path);
        let mut current = String::new();
        let components: Vec<_> = p.components().collect();
        for comp in &components[..components.len().saturating_sub(1)] {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(&comp.as_os_str().to_string_lossy());
            insert_dir(&mut nodes, &current, &comp.as_os_str().to_string_lossy());
        }
    }

    // Insert file nodes
    for (path, idx) in files {
        let name = Path::new(path)
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        nodes.insert(
            path.clone(),
            TreeNode {
                name,
                path: path.clone(),
                depth: path.matches('/').count(),
                is_dir: false,
                expanded: false,
                entry_idx: Some(*idx),
            },
        );
    }

    nodes.into_values().collect()
}

/// Given a full tree, return indices of visible nodes (respecting collapsed dirs).
pub fn visible(tree: &[TreeNode]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut skip_below: Option<usize> = None;

    for (i, node) in tree.iter().enumerate() {
        if let Some(depth) = skip_below {
            if node.depth > depth {
                continue;
            }
            skip_below = None;
        }
        out.push(i);
        if node.is_dir && !node.expanded {
            skip_below = Some(node.depth);
        }
    }

    out
}

fn insert_dir_chain(nodes: &mut BTreeMap<String, TreeNode>, dir_path: &str) {
    let p = Path::new(dir_path);
    let mut current = String::new();
    for comp in p.components() {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(&comp.as_os_str().to_string_lossy());
        insert_dir(nodes, &current, &comp.as_os_str().to_string_lossy());
    }
}

fn insert_dir(nodes: &mut BTreeMap<String, TreeNode>, path: &str, name: &str) {
    nodes.entry(path.to_string()).or_insert_with(|| TreeNode {
        name: name.to_string(),
        path: path.to_string(),
        depth: path.matches('/').count(),
        is_dir: true,
        expanded: true,
        entry_idx: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_empty() {
        let tree = build(&[], &[]);
        assert!(tree.is_empty());
    }

    #[test]
    fn build_single_file() {
        let tree = build(&[("foo.txt".into(), 0)], &[]);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].name, "foo.txt");
        assert!(!tree[0].is_dir);
        assert_eq!(tree[0].entry_idx, Some(0));
        assert_eq!(tree[0].depth, 0);
    }

    #[test]
    fn build_creates_parent_dirs() {
        let tree = build(&[(".config/fish/config.fish".into(), 0)], &[]);
        assert_eq!(tree.len(), 3);

        assert!(tree[0].is_dir);
        assert_eq!(tree[0].name, ".config");
        assert_eq!(tree[0].path, ".config");
        assert_eq!(tree[0].depth, 0);

        assert!(tree[1].is_dir);
        assert_eq!(tree[1].name, "fish");
        assert_eq!(tree[1].path, ".config/fish");
        assert_eq!(tree[1].depth, 1);

        assert!(!tree[2].is_dir);
        assert_eq!(tree[2].name, "config.fish");
        assert_eq!(tree[2].entry_idx, Some(0));
        assert_eq!(tree[2].depth, 2);
    }

    #[test]
    fn build_multiple_files_shared_parent() {
        let files = vec![
            (".config/a.conf".into(), 0),
            (".config/b.conf".into(), 1),
        ];
        let tree = build(&files, &[]);
        // .config (dir), a.conf, b.conf
        assert_eq!(tree.len(), 3);
        assert!(tree[0].is_dir);
        assert_eq!(tree[1].entry_idx, Some(0));
        assert_eq!(tree[2].entry_idx, Some(1));
    }

    #[test]
    fn build_with_extra_dirs() {
        let tree = build(&[], &[".config/hypr".into(), ".config/kitty".into()]);
        // .config, .config/hypr, .config/kitty
        assert_eq!(tree.len(), 3);
        assert!(tree.iter().all(|n| n.is_dir));
        assert_eq!(tree[0].path, ".config");
        assert_eq!(tree[1].path, ".config/hypr");
        assert_eq!(tree[2].path, ".config/kitty");
    }

    #[test]
    fn build_extra_dirs_dont_duplicate_file_parents() {
        let files = vec![(".config/fish/config.fish".into(), 0)];
        let dirs = vec![".config/fish".into()];
        let tree = build(&files, &dirs);
        // .config, .config/fish, config.fish — no duplicates
        assert_eq!(tree.len(), 3);
        let dir_count = tree.iter().filter(|n| n.is_dir && n.path == ".config/fish").count();
        assert_eq!(dir_count, 1);
    }

    #[test]
    fn build_sorted_by_path() {
        let files = vec![
            (".zshrc".into(), 0),
            (".bashrc".into(), 1),
            (".config/a.conf".into(), 2),
        ];
        let tree = build(&files, &[]);
        let paths: Vec<&str> = tree.iter().map(|n| n.path.as_str()).collect();
        assert_eq!(paths, vec![".bashrc", ".config", ".config/a.conf", ".zshrc"]);
    }

    // ── visible() tests ─────────────────────────────────────────────

    #[test]
    fn visible_all_expanded() {
        let files = vec![
            (".config/a.conf".into(), 0),
            (".config/b.conf".into(), 1),
        ];
        let tree = build(&files, &[]);
        let vis = visible(&tree);
        assert_eq!(vis.len(), 3); // dir + 2 files
    }

    #[test]
    fn visible_collapsed_dir_hides_children() {
        let files = vec![
            (".config/a.conf".into(), 0),
            (".config/b.conf".into(), 1),
        ];
        let mut tree = build(&files, &[]);
        tree[0].expanded = false; // collapse .config
        let vis = visible(&tree);
        assert_eq!(vis.len(), 1); // only .config dir
        assert_eq!(tree[vis[0]].path, ".config");
    }

    #[test]
    fn visible_nested_collapse() {
        let files = vec![
            (".config/fish/config.fish".into(), 0),
            (".config/kitty/kitty.conf".into(), 1),
        ];
        let mut tree = build(&files, &[]);
        // collapse .config/fish but keep .config expanded
        for n in &mut tree {
            if n.path == ".config/fish" { n.expanded = false; }
        }
        let vis = visible(&tree);
        let paths: Vec<&str> = vis.iter().map(|&i| tree[i].path.as_str()).collect();
        // .config, .config/fish (collapsed), .config/kitty, kitty.conf
        assert_eq!(paths, vec![".config", ".config/fish", ".config/kitty", ".config/kitty/kitty.conf"]);
    }

    #[test]
    fn visible_sibling_dirs_independent() {
        let files = vec![
            ("a/file1".into(), 0),
            ("b/file2".into(), 1),
        ];
        let mut tree = build(&files, &[]);
        // collapse "a" only
        for n in &mut tree {
            if n.path == "a" { n.expanded = false; }
        }
        let vis = visible(&tree);
        let paths: Vec<&str> = vis.iter().map(|&i| tree[i].path.as_str()).collect();
        assert_eq!(paths, vec!["a", "b", "b/file2"]);
    }

    #[test]
    fn file_depth_matches_slash_count() {
        let files = vec![("a/b/c/d.txt".into(), 0)];
        let tree = build(&files, &[]);
        let file_node = tree.iter().find(|n| n.name == "d.txt").unwrap();
        assert_eq!(file_node.depth, 3);
    }
}
