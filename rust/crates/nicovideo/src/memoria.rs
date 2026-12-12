//! Cosa NicoVideo ricorda da una volta all'altra: il volume, e dove si era
//! arrivati in ogni video (come VLC e mpv), in memoria.json nella cartella
//! delle app Nico. Un video si riconosce dal percorso e dalla misura: se il
//! file cambia, la posizione si dimentica. Un video in rete dall'indirizzo
//! (la misura e' zero), e solo se ha una durata: le dirette no.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Quanti video si ricordano al piu' (i piu' recenti).
const KEEP: usize = 300;
/// Nei primi secondi non si ricorda niente: si ricomincia da capo.
const BEGIN: f64 = 10.0;
/// A meno di tanto dalla fine il video e' visto: si dimentica.
const END: f64 = 15.0;

/// Dove si era arrivati in un video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Spot {
    path: PathBuf,
    /// La misura del file, in byte.
    size: u64,
    seconds: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Memoria {
    /// Da 0 a 1 (`None`: mai cambiato).
    #[serde(default)]
    pub volume: Option<f32>,
    #[serde(default)]
    pub muted: bool,
    /// Dal piu' recente.
    #[serde(default)]
    spots: Vec<Spot>,
}

impl Memoria {
    /// Dove sta: accanto all'aspetto comune delle app Nico.
    pub fn path() -> Option<PathBuf> {
        dirs::data_dir().map(|d| d.join("Nico").join("NicoVideo").join("memoria.json"))
    }

    /// Quella scritta in `path`; vuota se non c'e' o non si legge.
    pub fn load(path: &Path) -> Memoria {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// La scrive in `path`: prima in un file accanto, poi al suo posto (mai
    /// un file a meta').
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.parziale");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    }

    /// Da dove riprendere `video`, se lo si era lasciato a meta' (e il file
    /// e' ancora quello).
    pub fn resume(&self, video: &Path) -> Option<f64> {
        let size = size(video)?;
        self.spots.iter().find(|s| s.path == video && s.size == size).map(|s| s.seconds)
    }

    /// In `video`, lungo `duration`, si e' arrivati a `seconds`: si ricorda
    /// (in cima), o si dimentica se si era all'inizio o alla fine.
    pub fn remember(&mut self, video: &Path, seconds: f64, duration: Option<f64>) {
        self.spots.retain(|s| s.path != video);
        let near_end = duration.is_some_and(|d| seconds > d - END || seconds > d * 0.97);
        if seconds < BEGIN || near_end {
            return;
        }
        // le dirette (in rete, senza durata) non hanno un punto a cui tornare
        if crate::rete::url_of(video).is_some() && duration.is_none() {
            return;
        }
        let Some(size) = size(video) else { return };
        self.spots.insert(0, Spot { path: video.to_owned(), size, seconds });
        self.spots.truncate(KEEP);
    }
}

/// La misura del file; zero per un indirizzo.
fn size(video: &Path) -> Option<u64> {
    match crate::rete::url_of(video) {
        Some(_) => Some(0),
        None => std::fs::metadata(video).ok().map(|m| m.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ricorda_dove_si_era_arrivati_e_il_volume() {
        let dir = std::env::temp_dir().join(format!("nicovideo-memoria-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (film, altro) = (dir.join("Film.mkv"), dir.join("Altro.mkv"));
        std::fs::write(&film, [0u8; 100]).unwrap();
        std::fs::write(&altro, [0u8; 10]).unwrap();
        let mut m = Memoria { volume: Some(0.4), ..Memoria::default() };
        m.remember(&film, 600.0, Some(5400.0));
        m.remember(&altro, 5.0, Some(5400.0));
        assert_eq!(m.resume(&film), Some(600.0));
        assert_eq!(m.resume(&altro), None, "all'inizio non si ricorda");
        // scritta e riletta
        let file = dir.join("memoria.json");
        m.save(&file).unwrap();
        let back = Memoria::load(&file);
        assert_eq!(back, m);
        assert_eq!(back.volume, Some(0.4));
        // alla fine si dimentica; un file cambiato non si riprende
        m.remember(&film, 5390.0, Some(5400.0));
        assert_eq!(m.resume(&film), None);
        m.remember(&film, 700.0, Some(5400.0));
        std::fs::write(&film, [0u8; 101]).unwrap();
        assert_eq!(m.resume(&film), None, "e' un altro file");
        // in rete: dall'indirizzo, ma le dirette no
        let (vod, live) = (Path::new("https://tv.it/film/master.m3u8"), Path::new("https://tv.it/diretta.m3u8"));
        m.remember(vod, 900.0, Some(5400.0));
        m.remember(live, 900.0, None);
        assert_eq!((m.resume(vod), m.resume(live)), (Some(900.0), None));
        // non si legge: vuota
        std::fs::write(&file, b"{rotto").unwrap();
        assert_eq!(Memoria::load(&file), Memoria::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_ricorda_piu_di_tanti_video() {
        let dir = std::env::temp_dir().join(format!("nicovideo-memoria-tanti-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("v.mkv");
        std::fs::write(&video, [0u8; 1]).unwrap();
        let mut m = Memoria::default();
        for i in 0..KEEP + 5 {
            m.spots.push(Spot { path: dir.join(format!("{i}.mkv")), size: 1, seconds: 60.0 });
        }
        m.remember(&video, 60.0, None);
        assert_eq!(m.spots.len(), KEEP);
        assert_eq!(m.spots[0].path, video, "il piu' recente in cima");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
