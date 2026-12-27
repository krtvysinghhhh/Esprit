use anyhow::Result;
use std::{fs, io::Read, path::Path};

const MAX_BYTES: u64 = 2 * 1024 * 1024;

pub(crate) fn allowed(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    !name.starts_with('.')
        && !matches!(
            name.as_str(),
            "node_modules"
                | "target"
                | "dist"
                | "build"
                | "vendor"
                | "coverage"
                | "__pycache__"
                | "venv"
                | "out"
                | "login data"
                | "cookies"
                | "auth.json"
                | "user data"
                | "browserprofiles"
                | "keychains"
                | "aws"
                | "gcloud"
                | "azure"
                | "id_rsa"
                | "id_ed25519"
                | "id_dsa"
                | "id_ecdsa"
                | "index.db"
                | "index.db-wal"
                | "index.db-shm"
                | "index.db-journal"
        )
        && !name.starts_with("credentials")
        && !name.starts_with("token")
        && !name.starts_with("service_account")
        && !name.starts_with("secret")
        && !name.starts_with("service-account")
        && !matches!(
            name.rsplit('.').next(),
            Some(
                "pem"
                    | "key"
                    | "p12"
                    | "pfx"
                    | "jks"
                    | "env"
                    | "der"
                    | "sqlite"
                    | "sqlite3"
                    | "db"
                    | "kdbx"
                    | "gguf"
            )
        )
}

pub(crate) fn read(path: &Path) -> Result<Option<String>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Ok(None);
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&meta) > 1 {
        return Ok(None);
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES || bytes.contains(&0) {
        return Ok(None);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    // A newline-only file can otherwise amplify a small input into millions of rows.
    if text.lines().nth(65_536).is_some()
        || text.contains("PRIVATE KEY-----")
        || text.contains("AKIA")
        || text.contains("eyJhbGciOi")
    {
        return Ok(None);
    }
    Ok(Some(text))
}

pub(crate) fn language(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => "Rust",
        "py" => "Python",
        "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
        "ts" | "tsx" => "TypeScript",
        "go" => "Go",
        "java" => "Java",
        "kt" => "Kotlin",
        "c" | "h" => "C",
        "cpp" | "cc" | "cxx" | "hpp" => "C++",
        "cs" => "C#",
        "rb" => "Ruby",
        "php" => "PHP",
        "swift" => "Swift",
        "scala" => "Scala",
        "toml" => "TOML",
        "json" => "JSON",
        "yaml" | "yml" => "YAML",
        "md" | "mdx" => "Markdown",
        "html" | "htm" => "HTML",
        "css" | "scss" | "sass" => "CSS",
        "sh" | "bash" | "zsh" => "Shell",
        "sql" => "SQL",
        "txt" => "Text",
        _ => "Unknown",
    }
}
