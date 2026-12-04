//! Builds the folder rows for the tree view of a changes group.

use std::collections::BTreeMap;

use git::repository::RepoPath;
use gpui::SharedString;

pub(super) enum TreeRow<T> {
    Directory {
        path: RepoPath,
        /// Folder names joined with `/` when a folder holds a single folder.
        name: SharedString,
        depth: usize,
        expanded: bool,
    },
    File {
        item: T,
        depth: usize,
    },
}

struct TreeNode<T> {
    name: SharedString,
    path: Option<RepoPath>,
    children: BTreeMap<SharedString, TreeNode<T>>,
    files: Vec<T>,
}

impl<T> Default for TreeNode<T> {
    fn default() -> Self {
        Self {
            name: SharedString::default(),
            path: None,
            children: BTreeMap::new(),
            files: Vec::new(),
        }
    }
}

pub(super) fn build_rows<T: Clone>(
    entries: Vec<T>,
    path_of: impl Fn(&T) -> &RepoPath,
    is_collapsed: impl Fn(&RepoPath) -> bool,
) -> Vec<TreeRow<T>> {
    let mut root = TreeNode::default();
    for entry in entries {
        let path = path_of(&entry).clone();
        let components = path.components().collect::<Vec<_>>();
        if components.is_empty() {
            root.files.push(entry);
            continue;
        }

        let mut current = &mut root;
        let mut current_path = String::new();
        for (ix, component) in components.iter().enumerate() {
            if ix + 1 == components.len() {
                break;
            }
            if !current_path.is_empty() {
                current_path.push('/');
            }
            current_path.push_str(component);
            let Ok(directory_path) = RepoPath::new(&current_path) else {
                continue;
            };
            let name = SharedString::from(component.to_string());
            current = current
                .children
                .entry(name.clone())
                .or_insert_with(|| TreeNode {
                    name,
                    path: Some(directory_path),
                    ..Default::default()
                });
        }
        current.files.push(entry);
    }

    let mut rows = Vec::new();
    flatten(&root, 0, &path_of, &is_collapsed, &mut rows);
    rows
}

fn flatten<T: Clone>(
    node: &TreeNode<T>,
    depth: usize,
    path_of: &impl Fn(&T) -> &RepoPath,
    is_collapsed: &impl Fn(&RepoPath) -> bool,
    rows: &mut Vec<TreeRow<T>>,
) {
    for child in node.children.values() {
        let (terminal, name) = compact_directory_chain(child);
        let Some(path) = terminal.path.clone().or_else(|| child.path.clone()) else {
            continue;
        };
        let expanded = !is_collapsed(&path);
        rows.push(TreeRow::Directory {
            path,
            name,
            depth,
            expanded,
        });
        if expanded {
            flatten(terminal, depth + 1, path_of, is_collapsed, rows);
        }
    }

    // Folders come first; files follow by name.
    let mut files = node.files.iter().collect::<Vec<_>>();
    files.sort_by(|left, right| {
        path_of(left)
            .file_name()
            .cmp(&path_of(right).file_name())
            .then_with(|| path_of(left).cmp(path_of(right)))
    });
    rows.extend(
        files
            .into_iter()
            .cloned()
            .map(|item| TreeRow::File { item, depth }),
    );
}

fn compact_directory_chain<T>(mut node: &TreeNode<T>) -> (&TreeNode<T>, SharedString) {
    let mut parts = vec![node.name.clone()];
    while node.files.is_empty() && node.children.len() == 1 {
        let Some(child) = node.children.values().next() else {
            break;
        };
        if child.path.is_none() {
            break;
        }
        parts.push(child.name.clone());
        node = child;
    }
    (node, SharedString::from(parts.join("/")))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn repo_path(path: &str) -> RepoPath {
        RepoPath::new(path).expect("test path should be a valid repo path")
    }

    fn tree_rows(paths: &[&str], collapsed: &[&str]) -> Vec<(SharedString, bool, usize)> {
        let entries = paths.iter().map(|path| repo_path(path)).collect::<Vec<_>>();
        let collapsed = collapsed
            .iter()
            .map(|path| repo_path(path))
            .collect::<HashSet<_>>();
        build_rows(entries, |path| path, |path| collapsed.contains(path))
            .into_iter()
            .map(|row| match row {
                TreeRow::Directory {
                    path: _,
                    name,
                    depth,
                    expanded,
                } => (name, expanded, depth),
                TreeRow::File { item, depth } => (
                    SharedString::from(
                        item.file_name()
                            .expect("file should have a name")
                            .to_owned(),
                    ),
                    true,
                    depth,
                ),
            })
            .collect()
    }

    #[test]
    fn test_joined_folders() {
        let rows = tree_rows(&["blog/posts/a.md", "blog/posts/b.md"], &[]);
        assert_eq!(rows[0].0.as_ref(), "blog/posts");
        assert_eq!(rows[0].2, 0);
        assert_eq!(
            &rows[1..],
            &[
                (SharedString::from("a.md"), true, 1),
                (SharedString::from("b.md"), true, 1),
            ]
        );
    }

    #[test]
    fn test_folders_first_then_files_sorted_by_name() {
        let rows = tree_rows(&["z.txt", "a.txt", "docs/post.md", "docs/Intro.md"], &[]);
        assert_eq!(rows[0].0.as_ref(), "docs");
        assert_eq!(rows[1].0.as_ref(), "Intro.md");
        assert_eq!(rows[2].0.as_ref(), "post.md");
        assert_eq!(rows[3].0.as_ref(), "a.txt");
        assert_eq!(rows[4].0.as_ref(), "z.txt");
    }

    #[test]
    fn test_collapsed_folder_hides_its_files() {
        let rows = tree_rows(&["src/main.rs"], &["src"]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.as_ref(), "src");
        assert!(!rows[0].1);

        let rows = tree_rows(&["src/main.rs", "top.rs"], &["src"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].0.as_ref(), "top.rs");
        assert_eq!(rows[1].2, 0);
    }
}
