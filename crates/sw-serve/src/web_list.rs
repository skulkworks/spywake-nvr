//! Lists a web application build directory into the closed set of files the server embeds. Shared by `build.rs` and
//! the unit tests. Only `index.html` and files under `assets/` are allowed, each named with plain characters and an
//! extension in the fixed MIME table; anything else is an error, so nothing is ever served with a guessed type.
//! Inside the directory every entry must be a regular file or a real directory: a symbolic link anywhere below it is
//! an error, so nothing from outside the directory is listed (the directory itself may be reached through links).
//! `<file>.br` beside a listed file is its brotli copy, made by the web build: never a file of its own.
use std::path::{Path, PathBuf};

/// The entry document's MIME type.
pub const HTML: &str = "text/html; charset=utf-8";
/// MIME type by extension, for files under `assets/`.
pub const TYPES: &[(&str, &str)] = &[
    ("css", "text/css; charset=utf-8"),
    ("js", "text/javascript; charset=utf-8"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("json", "application/json"),
    ("webmanifest", "application/manifest+json"),
    ("map", "application/json"),
    ("svg", "image/svg+xml"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("ico", "image/x-icon"),
    ("woff2", "font/woff2"),
    ("woff", "font/woff"),
    ("txt", "text/plain; charset=utf-8"),
];

/// One file to embed: the exact path it is served at, its MIME type and where it is read from at build time.
pub struct File {
    pub route: String,
    pub mime: &'static str,
    pub path: PathBuf,
    /// Where its brotli copy is, if the build made one.
    pub br: Option<PathBuf>,
}

/// The files of `dir`, the entry document first and the rest by route.
pub fn list(dir: &Path) -> Result<Vec<File>, String> {
    if !dir.is_dir() {
        return Err(format!(
            "{} is not a directory: build the web application first, or set SW_WEB_DIST to its build output",
            dir.display()
        ));
    }
    let index = dir.join("index.html");
    if std::fs::symlink_metadata(&index).is_err() {
        return Err(format!(
            "{} has no index.html: build the web application first, or set SW_WEB_DIST to its build output",
            dir.display()
        ));
    }
    let mut files = vec![];
    for name in names(dir)? {
        let path = dir.join(&name);
        match (name.as_str(), kind(&path)?) {
            ("index.html", Kind::File) => files.push(File {
                route: "/".into(),
                mime: HTML,
                path,
                br: None,
            }),
            ("index.html.br", Kind::File) => copy(path, &mut files)?,
            ("assets", Kind::Dir) => walk(&path, "/assets", &mut files)?,
            ("index.html", Kind::Dir) => {
                return Err(format!("{} is not a regular file", path.display()));
            }
            _ => {
                return Err(format!(
                    "{} is not served: only index.html and files under assets/ are",
                    path.display()
                ));
            }
        }
    }
    files.sort_by(|a, b| a.route.cmp(&b.route));
    Ok(files)
}

/// The entry names of one directory, sorted, each checked to be plain: ASCII letters, digits, `.`, `-` and `_`,
/// not starting with a dot.
fn names(dir: &Path) -> Result<Vec<String>, String> {
    let mut names = vec![];
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .filter(|n| {
                !n.starts_with('.')
                    && n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            })
            .ok_or_else(|| {
                format!(
                    "{} has a name that is not served (plain letters, digits, '.', '-' and '_' only, no leading dot)",
                    entry.path().display()
                )
            })?;
        names.push(name.to_owned());
    }
    names.sort();
    Ok(names)
}

/// What an entry inside the directory is, by its own metadata (links are not followed).
enum Kind {
    File,
    Dir,
}

/// A regular file or a real directory; a symbolic link or anything else (a FIFO, a socket, a device) is an error.
fn kind(path: &Path) -> Result<Kind, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t = meta.file_type();
    if t.is_symlink() {
        Err(format!(
            "{} is a symbolic link: nothing outside the build directory is embedded, so links inside it are refused",
            path.display()
        ))
    } else if t.is_dir() {
        Ok(Kind::Dir)
    } else if t.is_file() {
        Ok(Kind::File)
    } else {
        Err(format!(
            "{} is not a regular file or directory",
            path.display()
        ))
    }
}

fn walk(dir: &Path, route: &str, files: &mut Vec<File>) -> Result<(), String> {
    for name in names(dir)? {
        let path = dir.join(&name);
        let route = format!("{route}/{name}");
        if let Kind::Dir = kind(&path)? {
            walk(&path, &route, files)?;
            continue;
        }
        if name.ends_with(".br") {
            copy(path, files)?;
            continue;
        }
        let mime = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|e| TYPES.iter().find(|(x, _)| *x == e))
            .map(|(_, m)| *m)
            .ok_or_else(|| {
                format!(
                    "{} has an extension with no MIME type in the server's table",
                    path.display()
                )
            })?;
        files.push(File {
            route,
            mime,
            path,
            br: None,
        });
    }
    Ok(())
}

/// Gives the brotli copy at `path` to the file it is of, which is listed already: names are sorted.
fn copy(path: PathBuf, files: &mut [File]) -> Result<(), String> {
    let of = path.with_extension("");
    let file = files.iter_mut().find(|f| f.path == of).ok_or_else(|| {
        format!(
            "{} is the brotli copy of a file that is not there",
            path.display()
        )
    })?;
    file.br = Some(path);
    Ok(())
}
