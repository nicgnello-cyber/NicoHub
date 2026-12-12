//! La cartella come playlist: il video prima e quello dopo, nell'ordine dei
//! nomi come lo mettono i sistemi ("Episodio 2" prima di "Episodio 10",
//! senza badare alle maiuscole).

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Le estensioni dei video e degli audio che NicoVideo apre.
pub const EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "wmv", "asf", "flv", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "ogv",
    "3gp", "mp3", "m4a", "aac", "flac", "ogg", "opus", "wav", "wma",
];

/// Un video o un audio, dal nome.
pub fn is_media(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// I video e gli audio della cartella di `path`, in ordine naturale.
pub fn siblings(path: &Path) -> Vec<PathBuf> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| is_media(p)).collect();
    files.sort_by(|a, b| natural(&name(a), &name(b)));
    files
}

/// Il file dopo (`forward`) o prima di `path` nella sua cartella.
pub fn neighbour(path: &Path, forward: bool) -> Option<PathBuf> {
    let files = siblings(path);
    let here = files.iter().position(|f| f.file_name() == path.file_name())?;
    let there = if forward { here.checked_add(1)? } else { here.checked_sub(1)? };
    files.get(there).cloned()
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// L'ordine naturale: i numeri dentro i nomi si confrontano come numeri.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let number = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        it.next();
                    }
                    digits
                };
                let (na, nb) = (number(&mut a), number(&mut b));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let order = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)).then_with(|| na.len().cmp(&nb.len()));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i_numeri_come_numeri() {
        let mut names = vec!["episodio 10.mkv", "episodio 2.mkv", "episodio 1.mkv", "episodio 02b.mkv", "extra.mkv"];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["episodio 1.mkv", "episodio 2.mkv", "episodio 02b.mkv", "episodio 10.mkv", "extra.mkv"]);
        assert_eq!(natural("a", "a"), Ordering::Equal);
        assert_eq!(natural("a1", "a01"), Ordering::Less, "a parita' di numero, prima il piu' corto");
    }

    #[test]
    fn il_prima_e_il_dopo_nella_cartella() {
        let dir = std::env::temp_dir().join(format!("nicovideo-cartella-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["Ep 1.mkv", "Ep 2.MP4", "Ep 10.mkv", "note.txt", "Ep 2.srt"] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let names = |list: Vec<PathBuf>| -> Vec<String> {
            list.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
        };
        assert_eq!(names(siblings(&dir.join("Ep 1.mkv"))), ["Ep 1.mkv", "Ep 2.MP4", "Ep 10.mkv"]);
        let ep2 = dir.join("Ep 2.MP4");
        assert_eq!(neighbour(&ep2, true), Some(dir.join("Ep 10.mkv")));
        assert_eq!(neighbour(&ep2, false), Some(dir.join("Ep 1.mkv")));
        assert_eq!(neighbour(&dir.join("Ep 10.mkv"), true), None, "l'ultimo");
        assert_eq!(neighbour(&dir.join("Ep 1.mkv"), false), None, "il primo");
        assert!(is_media(&ep2) && !is_media(&dir.join("note.txt")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
