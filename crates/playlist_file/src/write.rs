use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub title: String,
    pub duration_secs: Option<u64>,
}

pub fn write(
    file: &Path,
    name: &str,
    entries: &[Entry],
    roots: &[PathBuf],
) -> std::io::Result<usize> {
    let (text, written) = render(name, entries, file, roots);
    std::fs::write(file, text)?;
    Ok(written)
}

pub fn render(name: &str, entries: &[Entry], file: &Path, roots: &[PathBuf]) -> (String, usize) {
    let dir = file.parent().unwrap_or_else(|| Path::new(""));
    let mut text = String::from("#EXTM3U\r\n");
    let name = one_line(name);
    if !name.is_empty() {
        text.push_str("#PLAYLIST:");
        text.push_str(&name);
        text.push_str("\r\n");
    }
    let mut written = 0;
    for entry in entries {
        let Some(line) = entry_line(&entry.path, dir, roots) else {
            continue;
        };
        let duration = entry
            .duration_secs
            .map_or_else(|| "-1".to_string(), |secs| secs.to_string());
        text.push_str("#EXTINF:");
        text.push_str(&duration);
        text.push(',');
        text.push_str(&one_line(&entry.title));
        text.push_str("\r\n");
        text.push_str(&line);
        text.push_str("\r\n");
        written += 1;
    }
    (text, written)
}

fn one_line(text: &str) -> String {
    text.split(['\r', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn entry_line(path: &Path, dir: &Path, roots: &[PathBuf]) -> Option<String> {
    let absolute = path.to_str()?;
    if absolute.contains(['\r', '\n']) || !path.is_absolute() {
        return None;
    }
    let travels_with = path.starts_with(dir)
        || roots
            .iter()
            .any(|root| path.starts_with(root) && dir.starts_with(root));
    if !travels_with || dir.as_os_str().is_empty() {
        return Some(absolute.to_string());
    }
    let mut path_parts = path.components().peekable();
    let mut dir_parts = dir.components().peekable();
    while let (Some(a), Some(b)) = (path_parts.peek(), dir_parts.peek())
        && a == b
    {
        path_parts.next();
        dir_parts.next();
    }
    let mut parts: Vec<&str> = Vec::new();
    for component in dir_parts {
        match component {
            Component::Normal(_) => parts.push(".."),
            _ => return Some(absolute.to_string()),
        }
    }
    for component in path_parts {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            _ => return Some(absolute.to_string()),
        }
    }
    let relative = parts.join("/");
    let first = parts.first().copied().unwrap_or_default();
    if relative.starts_with('#') || relative.starts_with(char::is_whitespace) || first.contains(':')
    {
        return Some(format!("./{relative}"));
    }
    Some(relative)
}
