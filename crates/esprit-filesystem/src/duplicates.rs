use anyhow::Result;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

pub fn duplicates(root: impl AsRef<Path>) -> Result<Vec<Vec<PathBuf>>> {
    // Group by size first: unique-sized files cannot be duplicates, so we
    // avoid hashing them at all.
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    #[cfg(unix)]
    let mut seen = std::collections::HashSet::new();
    for entry in WalkDir::new(root)
        .follow_root_links(false)
        .sort_by_file_name()
    {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let meta = entry.metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !seen.insert((meta.dev(), meta.ino())) {
                continue;
            }
        }
        let size = meta.len();
        by_size
            .entry(size)
            .or_default()
            .push(entry.path().to_path_buf());
    }

    let mut by_hash: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for files in by_size.into_values().filter(|v| v.len() > 1) {
        for path in files {
            let h = crate::hash::hash(&path)?;
            by_hash.entry(h).or_default().push(path);
        }
    }

    let mut groups: Vec<_> = by_hash.into_values().filter(|v| v.len() > 1).collect();
    groups.sort();
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn groups_only_files_with_matching_size_and_content() {
        let root = std::env::temp_dir().join(format!("esprit-dup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.txt"), "same").unwrap();
        fs::write(root.join("b.txt"), "same").unwrap();
        fs::write(root.join("c.txt"), "diff").unwrap();
        fs::write(root.join("d.txt"), "abcdef").unwrap();

        let groups = duplicates(&root).unwrap();
        assert_eq!(groups.len(), 1);
        let mut group = groups[0].clone();
        group.sort();
        assert_eq!(group, vec![root.join("a.txt"), root.join("b.txt")]);

        fs::remove_dir_all(root).unwrap();
    }
}
