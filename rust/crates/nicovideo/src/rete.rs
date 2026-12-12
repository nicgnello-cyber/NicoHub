//! I video in rete: http, https e HLS (le playlist .m3u8 della TV e dei
//! siti). Li scarica NicoVideo, in Rust (ureq, con rustls: niente OpenSSL
//! ne' librerie del sistema), e FFmpeg li legge come se fossero file:
//! FFmpeg resta senza rete.
//!
//! Come: FFmpeg non vede mai un indirizzo vero, ma nomi come
//! `file:nico/3.ts`, e ogni volta che vuole aprirne uno chiede a NicoVideo
//! (io_open). Il primo e' gia' aperto (cosi' si sa se e' una playlist: FFmpeg
//! la riconosce dal nome, .m3u8); nelle playlist gli indirizzi diventano
//! nomi prima che FFmpeg le legga, e un nome che non e' fra quelli dati non
//! si apre (una playlist non puo' far leggere i file del computer). FFmpeg
//! fa il resto: le varianti, l'audio e i sottotitoli a parte, i salti, le
//! dirette che si allungano. I segmenti cifrati (AES-128) li decifra
//! NicoVideo.
//!
//! Lo scaricare sta in un thread per richiesta, avanti di qualche mega: chi
//! legge aspetta al piu' un decimo di secondo alla volta, e si ferma subito
//! quando si chiude il video. Un salto in un file con i pezzi (Range) e'
//! una richiesta nuova da li'; uno piccolo in avanti si legge e si butta.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::Read;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::ffmpeg::{self, AVDictionary, AVERROR_EIO, AVERROR_EPERM, AVFormatContext, AVIOContext, Ffmpeg};

/// Il nome che FFmpeg vede al posto di un indirizzo: questo, un numero e
/// l'estensione dell'indirizzo.
const NAME: &str = "file:nico/";
/// Quanto si scarica alla volta.
const CHUNK: usize = 64 * 1024;
/// Quanti pezzi si scaricano avanti (64: quattro mega).
const AHEAD: usize = 64;
/// Un salto in avanti fin qui si legge e si butta, invece di chiedere da
/// capo.
const SKIP: u64 = 512 * 1024;
/// Le playlist, al piu'.
const MAX_PLAYLIST: u64 = 16 << 20;
/// Un segmento cifrato, al piu' (si decifra tutto insieme).
const MAX_SEGMENT: u64 = 256 << 20;
/// Quanto aspetta chi legge prima di guardare se deve fermarsi.
const POLL: Duration = Duration::from_millis(100);

/// L'indirizzo, se `path` e' un indirizzo http o https (dalla riga di
/// comando o incollato: viaggia come un percorso).
pub fn url_of(path: &Path) -> Option<&str> {
    path.to_str().filter(|s| is_url(s))
}

fn is_url(s: &str) -> bool {
    let lower = |n: usize| s.get(..n).map(str::to_ascii_lowercase);
    let rest = if lower(7).as_deref() == Some("http://") {
        &s[7..]
    } else if lower(8).as_deref() == Some("https://") {
        &s[8..]
    } else {
        return false;
    };
    // con un nome di computer, e senza spazi ne' a capo in mezzo
    !rest.is_empty() && !rest.starts_with('/') && !s.chars().any(char::is_whitespace)
}

/// L'indirizzo in un testo incollato (uno solo, con o senza spazi attorno).
pub fn from_text(text: &str) -> Option<String> {
    let text = text.trim();
    is_url(text).then(|| text.to_owned())
}

/// Un nome da mostrare per l'indirizzo: l'ultima parte del percorso (se dice
/// qualcosa: "master.m3u8" o "index.m3u8" no) e il computer.
pub fn title(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit('@').next().unwrap_or(host);
    let last = path.rsplit('/').find(|p| !p.is_empty()).map(unescape).unwrap_or_default();
    let stem = last.rsplit_once('.').map_or(last.as_str(), |(s, _)| s).to_ascii_lowercase();
    let generic = ["index", "master", "playlist", "manifest", "main", "prog_index", "chunklist", "stream"];
    if last.is_empty() || generic.contains(&stem.as_str()) { host.to_owned() } else { format!("{last} \u{b7} {host}") }
}

/// I %XX di un indirizzo, tornati caratteri (se fanno UTF-8).
fn unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// C'e' lo schema ("https:", "data:"...) all'inizio.
fn has_scheme(s: &str) -> bool {
    let Some(colon) = s.find(':') else { return false };
    let scheme = &s[..colon];
    scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
}

/// `rel` letto da dentro `base` (un indirizzo http o https), come dice la
/// RFC 3986: "seg/1.ts", "../a.ts", "/radice.ts", "//altro.com/x.ts".
pub fn resolve(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if has_scheme(rel) {
        return rel.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(net) = rel.strip_prefix("//") {
        return format!("{scheme}://{net}");
    }
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let without_fragment = base.split('#').next().unwrap_or(base);
    if rel.is_empty() {
        return without_fragment.to_owned();
    }
    if rel.starts_with('#') {
        return format!("{without_fragment}{rel}");
    }
    if rel.starts_with('?') {
        let path = if path.is_empty() { "/" } else { path };
        return format!("{scheme}://{authority}{path}{rel}");
    }
    let cut = rel.find(['?', '#']).unwrap_or(rel.len());
    let (rel_path, rel_tail) = rel.split_at(cut);
    let merged = if rel_path.starts_with('/') {
        rel_path.to_owned()
    } else {
        let dir = path.rfind('/').map_or("/", |i| &path[..=i]);
        format!("{dir}{rel_path}")
    };
    format!("{scheme}://{authority}{}{rel_tail}", remove_dots(&merged))
}

/// Un percorso senza "." e "..".
fn remove_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        match *part {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                out.pop();
                if last {
                    out.push("");
                }
            }
            p => out.push(p),
        }
    }
    format!("/{}", out.join("/"))
}

/// L'estensione dell'ultima parte del percorso ("ts", "m3u8"), se ne ha una
/// breve.
fn extension(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    let last = path.rsplit('/').next().unwrap_or(path);
    let (_, ext) = last.rsplit_once('.')?;
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| ext.to_ascii_lowercase())
}

/// Comincia una playlist (anche dopo il BOM e qualche spazio).
fn is_playlist(start: &[u8]) -> bool {
    let start = start.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(start);
    let skip = start.iter().take_while(|b| b.is_ascii_whitespace()).count();
    start[skip..].starts_with(b"#EXTM3U")
}

/// I nomi dati a FFmpeg e i loro indirizzi.
#[derive(Default)]
struct Names {
    urls: Vec<String>,
    index: HashMap<String, usize>,
}

/// La rete di un video aperto: chi scarica, i nomi, e quando fermarsi.
pub struct Net {
    ff: &'static Ffmpeg,
    agent: ureq::Agent,
    stop: Arc<AtomicBool>,
    names: Mutex<Names>,
    /// L'ultima cosa andata storta (per dire perche' un video non si apre).
    trouble: Mutex<Option<String>>,
}

impl Net {
    pub fn new(ff: &'static Ffmpeg, stop: Arc<AtomicBool>) -> Arc<Net> {
        Arc::new(Net { ff, agent: agent(), stop, names: Mutex::default(), trouble: Mutex::default() })
    }

    /// Il nome da dare a FFmpeg per `url` (sempre lo stesso per lo stesso
    /// indirizzo); `playlist`: finisce in .m3u8, perche' FFmpeg la riconosca.
    fn name(&self, url: &str, playlist: bool) -> String {
        let mut names = self.names.lock().unwrap_or_else(|e| e.into_inner());
        let n = match names.index.get(url) {
            Some(&n) => n,
            None => {
                let n = names.urls.len();
                names.urls.push(url.to_owned());
                names.index.insert(url.to_owned(), n);
                n
            }
        };
        let ext = if playlist { Some("m3u8".to_owned()) } else { extension(url) };
        match ext {
            Some(ext) => format!("{NAME}{n}.{ext}"),
            None => format!("{NAME}{n}"),
        }
    }

    /// L'indirizzo dietro un nome dato a FFmpeg; nessuno per gli altri.
    fn url(&self, name: &str) -> Option<String> {
        let rest = name.strip_prefix(NAME)?;
        let digits = rest.split('.').next()?;
        let n: usize = digits.parse().ok()?;
        let names = self.names.lock().unwrap_or_else(|e| e.into_inner());
        names.urls.get(n).cloned()
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn fail(&self, why: &str) {
        eprintln!("NicoVideo: rete: {why}");
        *self.trouble.lock().unwrap_or_else(|e| e.into_inner()) = Some(why.to_owned());
    }

    /// L'ultima cosa andata storta in rete.
    pub fn trouble(&self) -> Option<String> {
        self.trouble.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Le playlist dentro, i segmenti e le chiavi passano da qui: per il
    /// contesto di FFmpeg `ctx` (che non deve vivere piu' di `self`).
    ///
    /// # Safety
    /// `ctx` e' un contesto appena allocato.
    pub unsafe fn attach(self: &Arc<Self>, ctx: *mut AVFormatContext) {
        let me = Arc::as_ptr(self) as *mut c_void;
        // SAFETY: contesto valido; `self` vive piu' di lui (lo dice chi chiama)
        unsafe {
            (*ctx).opaque = me;
            (*ctx).io_open = Some(io_open);
            (*ctx).io_close2 = Some(io_close);
            (*ctx).interrupt_callback = ffmpeg::AVIOInterruptCB { callback: Some(interrupt), opaque: me };
        }
    }

    /// Le scelte per le playlist: gli indirizzi li controlla NicoVideo (solo
    /// i nomi dati, solo http e https), non le estensioni; niente
    /// connessioni tenute aperte (e' FFmpeg che non apre niente da se').
    pub fn options(&self) -> *mut AVDictionary {
        let mut dict = ptr::null_mut();
        let pairs = [
            (c"allowed_extensions", c"ALL"),
            (c"allowed_segment_extensions", c"ALL"),
            (c"extension_picky", c"0"),
            (c"http_persistent", c"0"),
            (c"http_multiple", c"0"),
        ];
        for (key, value) in pairs {
            // SAFETY: dizionario di FFmpeg, chiavi e valori C validi
            unsafe { self.ff.util.av_dict_set(&mut dict, key.as_ptr(), value.as_ptr(), 0) };
        }
        dict
    }
}

/// Chi scarica: TLS con rustls (le chiavi con ring), i certificati di
/// Mozilla; gli errori HTTP si guardano qui; il proxy del sistema, se c'e'.
///
/// ring e non aws-lc-rs (che rustls ora preferisce, per lo scambio di chiavi
/// post-quantistico): aws-lc-rs vuole cmake e un compilatore C per ognuno dei
/// sei sistemi, Windows ARM64 compreso; per guardare un video basta ring.
#[allow(deprecated)]
fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::WebPki)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .user_agent(concat!("NicoVideo/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent()
}

/// Cosa arriva da chi scarica.
enum Msg {
    Head(Head),
    Data(Vec<u8>),
    End,
    Fail(String),
}

/// La risposta, prima dei dati.
struct Head {
    /// Quanto e' lungo tutto il file, se lo si sa.
    len: Option<u64>,
    /// Si possono chiedere i pezzi (per i salti).
    ranges: bool,
    /// L'indirizzo dopo i rimandi: quelli nelle playlist si leggono da qui.
    url: String,
}

/// Un indirizzo che si sta scaricando, da `start` (fino a `end`, escluso).
struct Download {
    url: String,
    end: Option<u64>,
    head: Head,
    rx: Receiver<Msg>,
    chunk: Vec<u8>,
    at: usize,
    done: bool,
}

impl Download {
    /// Comincia, e aspetta la risposta.
    fn start(net: &Net, url: &str, start: u64, end: Option<u64>) -> Result<Download, String> {
        let (tx, rx) = mpsc::sync_channel(AHEAD);
        let (agent, stop, owned) = (net.agent.clone(), net.stop.clone(), url.to_owned());
        std::thread::Builder::new()
            .name("rete".into())
            .spawn(move || fetch(&agent, &stop, &owned, start, end, &tx))
            .map_err(|e| e.to_string())?;
        let head = match wait(net, &rx)? {
            Msg::Head(head) => head,
            Msg::Fail(why) => return Err(why),
            Msg::Data(_) | Msg::End => return Err("risposta senza intestazione".into()),
        };
        Ok(Download { url: url.to_owned(), end, head, rx, chunk: Vec::new(), at: 0, done: false })
    }

    /// Il pezzo dopo; `None` alla fine.
    fn next(&mut self, net: &Net) -> Result<Option<()>, String> {
        if self.done {
            return Ok(None);
        }
        match wait(net, &self.rx)? {
            Msg::Data(data) => {
                self.chunk = data;
                self.at = 0;
                Ok(Some(()))
            }
            Msg::End => {
                self.done = true;
                Ok(None)
            }
            Msg::Fail(why) => Err(why),
            Msg::Head(_) => Err("risposta doppia".into()),
        }
    }

    /// Tutto quello che resta, al piu' `max` byte.
    fn collect(mut self, net: &Net, max: u64) -> Result<Vec<u8>, String> {
        let mut all = self.chunk.split_off(self.at);
        while self.next(net)?.is_some() {
            all.extend_from_slice(&self.chunk);
            if all.len() as u64 > max {
                return Err(format!("{}: troppo grande", self.url));
            }
        }
        Ok(all)
    }

    /// I primi `n` byte (o meno, se il file e' piu' corto), senza
    /// consumarli.
    fn peek(&mut self, net: &Net, n: usize) -> Result<&[u8], String> {
        while self.chunk.len() - self.at < n && !self.done {
            let had = self.chunk.split_off(self.at);
            match self.next(net)? {
                Some(()) => {
                    let mut joined = had;
                    joined.extend_from_slice(&self.chunk);
                    self.chunk = joined;
                    self.at = 0;
                }
                None => {
                    self.chunk = had;
                    self.at = 0;
                }
            }
        }
        Ok(&self.chunk[self.at..])
    }
}

/// Il messaggio dopo da chi scarica, guardando ogni tanto se fermarsi.
fn wait(net: &Net, rx: &Receiver<Msg>) -> Result<Msg, String> {
    loop {
        if net.stopped() {
            return Err(STOPPED.into());
        }
        match rx.recv_timeout(POLL) {
            Ok(msg) => return Ok(msg),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err("scaricamento interrotto".into()),
        }
    }
}

/// Cosa dice chi legge quando il video si chiude.
const STOPPED: &str = "fermato";

/// Scarica `url` da `start` a `end` (escluso), un pezzo alla volta, finche'
/// chi legge li vuole.
fn fetch(agent: &ureq::Agent, stop: &AtomicBool, url: &str, start: u64, end: Option<u64>, tx: &SyncSender<Msg>) {
    use ureq::ResponseExt;
    let mut request = agent.get(url);
    if start > 0 || end.is_some() {
        let last = end.map(|e| e.saturating_sub(1).to_string()).unwrap_or_default();
        request = request.header("Range", &format!("bytes={start}-{last}"));
    }
    let response = match request.call() {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(Msg::Fail(format!("{url}: {e}")));
            return;
        }
    };
    let status = response.status().as_u16();
    if status != 200 && status != 206 {
        let _ = tx.send(Msg::Fail(format!("{url}: HTTP {status}")));
        return;
    }
    let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let ranged = status == 206;
    let len = if ranged {
        header("content-range").and_then(|r| total(&r))
    } else {
        header("content-length").and_then(|v| v.trim().parse().ok())
    };
    let ranges = ranged || header("accept-ranges").is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));
    let head = Head { len, ranges, url: response.get_uri().to_string() };
    let mut body = response.into_body().into_reader();
    // il server ha mandato tutto il file invece del pezzo: si salta fin li'
    if start > 0 && !ranged {
        let skipped = std::io::copy(&mut (&mut body).take(start), &mut std::io::sink());
        if skipped.map_or(true, |n| n < start) {
            let _ = tx.send(Msg::Fail(format!("{url}: il file finisce prima di {start}")));
            return;
        }
    }
    if tx.send(Msg::Head(head)).is_err() {
        return;
    }
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut buf = vec![0; CHUNK];
        match body.read(&mut buf) {
            Ok(0) => {
                let _ = tx.send(Msg::End);
                return;
            }
            Ok(n) => {
                buf.truncate(n);
                if tx.send(Msg::Data(buf)).is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(Msg::Fail(format!("{url}: {e}")));
                return;
            }
        }
    }
}

/// La lunghezza di tutto il file da "bytes 0-99/1234".
fn total(range: &str) -> Option<u64> {
    range.rsplit_once('/').and_then(|(_, n)| n.trim().parse().ok())
}

/// Un indirizzo aperto per FFmpeg.
struct Reader {
    net: Arc<Net>,
    source: Source,
    /// Dove si e', nel file (non dall'inizio della richiesta).
    pos: u64,
}

enum Source {
    /// Tutto in memoria (le playlist riscritte, i segmenti decifrati, le
    /// chiavi): `data` comincia al byte `base` del file.
    Memory { data: Vec<u8>, base: u64 },
    /// Si scarica man mano.
    Remote(Download),
}

/// Perche' una lettura non va: il video si chiude, o la rete.
enum Halt {
    Stop,
    Fail(String),
}

impl From<String> for Halt {
    fn from(why: String) -> Halt {
        if why == STOPPED { Halt::Stop } else { Halt::Fail(why) }
    }
}

impl Reader {
    /// Apre `url` da `start` (fino a `end`); `key`: un segmento cifrato
    /// (AES-128, con la chiave e il vettore iniziale).
    fn open(
        net: &Arc<Net>, url: &str, start: u64, end: Option<u64>, key: Option<([u8; 16], [u8; 16])>,
    ) -> Result<Reader, String> {
        let mut download = Download::start(net, url, start, end)?;
        let memory = |data, base| Reader { net: net.clone(), source: Source::Memory { data, base }, pos: base };
        if let Some((key, iv)) = key {
            let data = download.collect(net, MAX_SEGMENT)?;
            return Ok(memory(decrypt(data, key, iv).map_err(|e| format!("{url}: {e}"))?, start));
        }
        if start == 0 && is_playlist(download.peek(net, 16)?) {
            let base = download.head.url.clone();
            let data = download.collect(net, MAX_PLAYLIST)?;
            let text = rewrite(&String::from_utf8_lossy(&data), &base, net);
            return Ok(memory(text.into_bytes(), 0));
        }
        Ok(Reader { net: net.clone(), source: Source::Remote(download), pos: start })
    }

    fn playlist(&self) -> bool {
        matches!(&self.source, Source::Memory { data, .. } if is_playlist(data))
    }

    fn seekable(&self) -> bool {
        match &self.source {
            Source::Memory { .. } => true,
            Source::Remote(d) => d.head.ranges,
        }
    }

    fn len(&self) -> Option<u64> {
        match &self.source {
            Source::Memory { data, base } => Some(base + data.len() as u64),
            Source::Remote(d) => d.head.len,
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<usize, Halt> {
        match &mut self.source {
            Source::Memory { data, base } => {
                let from = self.pos.saturating_sub(*base) as usize;
                let n = buf.len().min(data.len().saturating_sub(from));
                buf[..n].copy_from_slice(&data[from..from + n]);
                self.pos += n as u64;
                Ok(n)
            }
            Source::Remote(d) => loop {
                let left = d.end.map_or(usize::MAX, |e| e.saturating_sub(self.pos).min(usize::MAX as u64) as usize);
                if left == 0 {
                    return Ok(0);
                }
                if d.at < d.chunk.len() {
                    let n = buf.len().min(d.chunk.len() - d.at).min(left);
                    buf[..n].copy_from_slice(&d.chunk[d.at..d.at + n]);
                    d.at += n;
                    self.pos += n as u64;
                    return Ok(n);
                }
                if d.next(&self.net)?.is_none() {
                    return Ok(0);
                }
            },
        }
    }

    fn seek(&mut self, to: u64) -> Result<u64, Halt> {
        if to == self.pos {
            return Ok(to);
        }
        let net = self.net.clone();
        match &mut self.source {
            Source::Memory { data, base } => {
                if to < *base || to > *base + data.len() as u64 {
                    return Err(Halt::Fail("salto fuori dal segmento".into()));
                }
                self.pos = to;
            }
            Source::Remote(d) => {
                // dentro il pezzo che si ha
                let chunk_start = self.pos - d.at as u64;
                if (chunk_start..=chunk_start + d.chunk.len() as u64).contains(&to) {
                    d.at = (to - chunk_start) as usize;
                    self.pos = to;
                    return Ok(to);
                }
                // poco piu' avanti: si legge e si butta
                if to > self.pos && to - self.pos <= SKIP {
                    let mut sink = vec![0; CHUNK];
                    while self.pos < to {
                        let want = ((to - self.pos) as usize).min(CHUNK);
                        if self.read(&mut sink[..want])? == 0 {
                            return Err(Halt::Fail("salto oltre la fine".into()));
                        }
                    }
                    return Ok(to);
                }
                if !d.head.ranges {
                    return Err(Halt::Fail("il server non da' i pezzi del file".into()));
                }
                let mut fresh = Download::start(&net, &d.url, to, d.end)?;
                // la lunghezza e i pezzi restano quelli della prima risposta
                fresh.head = Head { len: d.head.len.or(fresh.head.len), ..fresh.head };
                *d = fresh;
                self.pos = to;
            }
        }
        Ok(to)
    }
}

/// AES-128 in CBC, con il riempimento PKCS#7 (i segmenti HLS cifrati).
fn decrypt(mut data: Vec<u8>, key: [u8; 16], iv: [u8; 16]) -> Result<Vec<u8>, String> {
    use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
    let n = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &iv.into())
        .decrypt_padded::<Pkcs7>(&mut data)
        .map_err(|_| "non si decifra (chiave sbagliata?)".to_owned())?
        .len();
    data.truncate(n);
    Ok(data)
}

/// Sedici byte da 32 cifre esadecimali.
fn hex16(text: &str) -> Option<[u8; 16]> {
    let text = text.trim().trim_start_matches("0x");
    if text.len() != 32 {
        return None;
    }
    let mut out = [0; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

/// La playlist con gli indirizzi (le righe, e i URI="..." delle etichette)
/// letti da `base` e diventati nomi per FFmpeg. "data:" e gli schemi dei DRM
/// ("skd:") restano: FFmpeg non li apre.
fn rewrite(text: &str, base: &str, net: &Net) -> String {
    let named = |uri: &str| {
        let lower = uri.trim().to_ascii_lowercase();
        if has_scheme(&lower) && !lower.starts_with("http://") && !lower.starts_with("https://") {
            uri.to_owned()
        } else {
            net.name(&resolve(base, uri), false)
        }
    };
    let mut out = String::with_capacity(text.len() * 2);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
        } else if trimmed.starts_with('#') {
            out.push_str(&rewrite_attributes(trimmed, &named));
        } else {
            out.push_str(&named(trimmed));
        }
        out.push('\n');
    }
    out
}

/// I URI="..." di un'etichetta, passati per `named`.
fn rewrite_attributes(line: &str, named: &dyn Fn(&str) -> String) -> String {
    const KEY: &str = "URI=\"";
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find(KEY) {
        let attribute = i == 0 || matches!(rest.as_bytes()[i - 1], b':' | b',');
        let value_start = i + KEY.len();
        let Some(len) = rest[value_start..].find('"') else { break };
        out.push_str(&rest[..value_start]);
        let value = &rest[value_start..value_start + len];
        out.push_str(&if attribute { named(value) } else { value.to_owned() });
        rest = &rest[value_start + len..];
    }
    out.push_str(rest);
    out
}

/// Il primo indirizzo, aperto: per FFmpeg, il suo AVIO e il nome da dargli.
pub struct Opened {
    pub net: Arc<Net>,
    pub pb: *mut AVIOContext,
    pub name: CString,
}

/// Apre `url` (il video, o la playlist): il resto lo chiede FFmpeg.
pub fn open(ff: &'static Ffmpeg, url: &str, stop: Arc<AtomicBool>) -> Result<Opened, String> {
    let net = Net::new(ff, stop);
    let reader = Reader::open(&net, url, 0, None, None)?;
    let name = net.name(url, reader.playlist());
    let pb = avio(ff, reader).ok_or("memoria finita")?;
    let name = CString::new(name).expect("un nome senza zeri");
    Ok(Opened { net, pb, name })
}

/// Un AVIO di FFmpeg che legge da `reader`.
fn avio(ff: &Ffmpeg, reader: Reader) -> Option<*mut AVIOContext> {
    let seekable = reader.seekable();
    // SAFETY: memoria di FFmpeg, che la libera (o la si libera qui)
    let buffer = unsafe { ff.util.av_malloc(CHUNK) }.cast::<u8>();
    if buffer.is_null() {
        return None;
    }
    let opaque = Box::into_raw(Box::new(reader)).cast::<c_void>();
    // SAFETY: buffer di FFmpeg grande CHUNK; opaque e' un Reader, che le
    // funzioni sotto leggono e close libera
    let pb = unsafe { ff.format.avio_alloc_context(buffer, CHUNK as c_int, 0, opaque, Some(read), None, Some(seek)) };
    if pb.is_null() {
        // SAFETY: allocati qui, mai dati a nessuno
        unsafe {
            ff.util.av_free(buffer.cast());
            drop(Box::from_raw(opaque.cast::<Reader>()));
        }
        return None;
    }
    // SAFETY: appena allocato
    unsafe { (*pb).seekable = if seekable { ffmpeg::AVIO_SEEKABLE_NORMAL } else { 0 } };
    Some(pb)
}

/// Chiude un AVIO fatto da `avio`.
///
/// # Safety
/// `pb` viene da `avio` (o e' nullo), e non si usa piu'.
pub unsafe fn close(ff: &Ffmpeg, pb: *mut AVIOContext) {
    if pb.is_null() {
        return;
    }
    // SAFETY: AVIO di `avio`: il buffer e' di FFmpeg (forse cambiato da lui),
    // opaque il nostro Reader
    unsafe {
        let opaque = (*pb).opaque;
        ff.util.av_free((*pb).buffer.cast());
        (*pb).buffer = ptr::null_mut();
        let mut pb = pb;
        ff.format.avio_context_free(&mut pb);
        drop(Box::from_raw(opaque.cast::<Reader>()));
    }
}

unsafe extern "C" fn read(opaque: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    // SAFETY: opaque e' il Reader di `avio`; buf ha `size` byte
    let (reader, buf) =
        unsafe { (&mut *opaque.cast::<Reader>(), std::slice::from_raw_parts_mut(buf, size.max(0) as usize)) };
    match reader.read(buf) {
        Ok(0) => ffmpeg::AVERROR_EOF,
        Ok(n) => n as c_int,
        Err(Halt::Stop) => ffmpeg::AVERROR_EXIT,
        Err(Halt::Fail(why)) => {
            reader.net.fail(&why);
            AVERROR_EIO
        }
    }
}

unsafe extern "C" fn seek(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: opaque e' il Reader di `avio`
    let reader = unsafe { &mut *opaque.cast::<Reader>() };
    let whence = whence & !ffmpeg::AVSEEK_FORCE;
    if whence == ffmpeg::AVSEEK_SIZE {
        return reader.len().map_or(-1, |n| n as i64);
    }
    let to = match whence {
        0 => offset,
        1 => reader.pos as i64 + offset,
        2 => match reader.len() {
            Some(len) => len as i64 + offset,
            None => return AVERROR_EIO as i64,
        },
        _ => return AVERROR_EIO as i64,
    };
    if to < 0 {
        return AVERROR_EIO as i64;
    }
    match reader.seek(to as u64) {
        Ok(at) => at as i64,
        Err(Halt::Stop) => ffmpeg::AVERROR_EXIT as i64,
        Err(Halt::Fail(why)) => {
            reader.net.fail(&why);
            AVERROR_EIO as i64
        }
    }
}

/// Il Net di un contesto (da `attach`), senza toccare chi lo tiene in vita.
///
/// # Safety
/// `s` e' un contesto passato da `attach`.
unsafe fn net_of(s: *mut AVFormatContext) -> Arc<Net> {
    // SAFETY: opaque e' un Arc<Net> vivo (da attach); se ne prende un'altra
    // copia senza consumare quella di chi l'ha dato
    unsafe {
        let shared = ManuallyDrop::new(Arc::from_raw((*s).opaque as *const Net));
        Arc::clone(&shared)
    }
}

/// FFmpeg vuole aprire `url` (una playlist dentro, un segmento, una chiave).
unsafe extern "C" fn io_open(
    s: *mut AVFormatContext, pb: *mut *mut AVIOContext, url: *const c_char, flags: c_int,
    options: *mut *mut AVDictionary,
) -> c_int {
    // SAFETY: contesto di `attach`; url stringa C; options dizionario (anche nullo)
    let (net, name, options) = unsafe {
        let options = if options.is_null() { ptr::null_mut() } else { *options };
        (net_of(s), CStr::from_ptr(url).to_string_lossy().into_owned(), options)
    };
    if flags & ffmpeg::AVIO_FLAG_WRITE != 0 {
        return AVERROR_EPERM;
    }
    // i segmenti cifrati: "crypto:" o "crypto+" davanti
    let (key, name) = match name.strip_prefix("crypto:").or_else(|| name.strip_prefix("crypto+")) {
        Some(rest) => {
            // SAFETY: dizionario di FFmpeg
            let get = |k: &CStr| unsafe { crate::media::dict(net.ff, options, k) };
            match get(c"key").as_deref().and_then(hex16).zip(get(c"iv").as_deref().and_then(hex16)) {
                Some(pair) => (Some(pair), rest.to_owned()),
                None => {
                    net.fail("segmento cifrato senza chiave");
                    return ffmpeg::AVERROR_INVALIDDATA;
                }
            }
        }
        None => (None, name),
    };
    let Some(real) = net.url(&name) else {
        eprintln!("NicoVideo: rete: {name} non e' un indirizzo dato, non si apre");
        return AVERROR_EPERM;
    };
    // un pezzo di un file (EXT-X-BYTERANGE)
    // SAFETY: dizionario di FFmpeg
    let number = |k: &CStr| unsafe { crate::media::dict(net.ff, options, k) }.and_then(|v| v.parse::<i64>().ok());
    let start = number(c"offset").filter(|&n| n > 0).unwrap_or(0) as u64;
    let end = number(c"end_offset").filter(|&n| n > 0).map(|n| n as u64);
    match Reader::open(&net, &real, start, end, key) {
        Ok(reader) => match avio(net.ff, reader) {
            Some(avio) => {
                // SAFETY: pb e' dove FFmpeg vuole il suo AVIO
                unsafe { *pb = avio };
                0
            }
            None => ffmpeg::AVERROR_ENOMEM,
        },
        Err(why) if why == STOPPED => ffmpeg::AVERROR_EXIT,
        Err(why) => {
            net.fail(&why);
            AVERROR_EIO
        }
    }
}

unsafe extern "C" fn io_close(s: *mut AVFormatContext, pb: *mut AVIOContext) -> c_int {
    // SAFETY: contesto di `attach`; pb aperto da io_open
    unsafe { close(net_of(s).ff, pb) };
    0
}

/// FFmpeg chiede se smettere (nelle attese delle dirette, fra un segmento e
/// l'altro).
unsafe extern "C" fn interrupt(opaque: *mut c_void) -> c_int {
    // SAFETY: opaque e' il Net di `attach`
    unsafe { (*opaque.cast::<Net>()).stopped() as c_int }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;

    #[test]
    fn gli_indirizzi() {
        assert_eq!(url_of(Path::new("https://example.com/a.mp4")), Some("https://example.com/a.mp4"));
        assert_eq!(url_of(Path::new("HTTP://example.com/live.m3u8")), Some("HTTP://example.com/live.m3u8"));
        assert_eq!(url_of(Path::new("/home/nico/video.mkv")), None);
        assert_eq!(url_of(Path::new("C:\\Video\\film.mkv")), None);
        assert_eq!(url_of(Path::new("https:///senza-computer")), None);
        assert_eq!(from_text("  https://example.com/a b\n"), None, "uno spazio in mezzo: non e' un indirizzo");
        assert_eq!(from_text("\nhttps://example.com/v.m3u8\n").as_deref(), Some("https://example.com/v.m3u8"));
        assert_eq!(from_text("ftp://example.com/x"), None);
        assert_eq!(from_text("ciao"), None);
    }

    #[test]
    fn i_titoli() {
        assert_eq!(title("https://example.com/video/Il%20porto.mp4?t=1"), "Il porto.mp4 \u{b7} example.com");
        assert_eq!(title("https://cdn.tv.it/live/master.m3u8"), "cdn.tv.it");
        assert_eq!(title("http://utente@example.com:8080/"), "example.com:8080");
        assert_eq!(title("https://example.com"), "example.com");
    }

    #[test]
    fn leggere_un_indirizzo_da_un_altro() {
        let base = "https://a.com/tv/hls/master.m3u8?tok=1";
        let r = |rel| resolve(base, rel);
        assert_eq!(r("v1/prog.m3u8"), "https://a.com/tv/hls/v1/prog.m3u8");
        assert_eq!(r("../audio/a.m3u8"), "https://a.com/tv/audio/a.m3u8");
        assert_eq!(r("../../../../x.ts"), "https://a.com/x.ts");
        assert_eq!(r("./seg 1.ts"), "https://a.com/tv/hls/seg 1.ts");
        assert_eq!(r("/radice.ts?x=1"), "https://a.com/radice.ts?x=1");
        assert_eq!(r("//cdn.b.com/s.ts"), "https://cdn.b.com/s.ts");
        assert_eq!(r("http://c.com/s.ts"), "http://c.com/s.ts");
        assert_eq!(r("?tok=2"), "https://a.com/tv/hls/master.m3u8?tok=2");
        assert_eq!(r("dir/./a/../b.ts"), "https://a.com/tv/hls/dir/b.ts");
        assert_eq!(r(".."), "https://a.com/tv/");
        assert_eq!(resolve("https://a.com", "s.ts"), "https://a.com/s.ts");
        assert_eq!(resolve("https://a.com:8443/x/", "s.ts"), "https://a.com:8443/x/s.ts");
    }

    #[test]
    fn le_estensioni() {
        assert_eq!(extension("https://a.com/x/seg12.ts?tok=a.b").as_deref(), Some("ts"));
        assert_eq!(extension("https://a.com/x/LIVE.M3U8").as_deref(), Some("m3u8"));
        assert_eq!(extension("https://a.com/x/segment"), None);
        assert_eq!(extension("https://a.com/x/a.verylongext"), None);
        assert!(is_playlist(b"\xEF\xBB\xBF #EXTM3U\n"));
        assert!(!is_playlist(b"\x00\x00\x00\x20ftypisom"));
    }

    #[test]
    fn i_nomi_per_ffmpeg() {
        let Some(ff) = crate::ffmpeg::tests::ffmpeg() else { return };
        let net = Net::new(ff, Arc::default());
        let a = net.name("https://a.com/live/seg1.ts?x", false);
        assert_eq!(a, "file:nico/0.ts");
        assert_eq!(net.name("https://a.com/live/seg1.ts?x", false), a, "lo stesso indirizzo, lo stesso nome");
        assert_eq!(net.name("https://a.com/live", true), "file:nico/1.m3u8");
        assert_eq!(net.name("https://a.com/key", false), "file:nico/2");
        assert_eq!(net.url("file:nico/1.m3u8").as_deref(), Some("https://a.com/live"));
        assert_eq!(net.url("file:nico/2").as_deref(), Some("https://a.com/key"));
        // tutto il resto non si apre
        assert_eq!(net.url("file:nico/9.ts"), None);
        assert_eq!(net.url("file:/etc/passwd"), None);
        assert_eq!(net.url("file:nico/../etc"), None);
    }

    #[test]
    fn le_playlist_riscritte() {
        let Some(ff) = crate::ffmpeg::tests::ffmpeg() else { return };
        let net = Net::new(ff, Arc::default());
        let text = "#EXTM3U\r\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"chiave.bin\",IV=0x01\r\n\
            #EXT-X-MAP:URI=\"init.mp4\"\r\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Italiano\",URI=\"https://cdn.it/a.m3u8\"\r\n\
            #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://drm\"\r\n\
            #EXTINF:4.0,\r\n\
            seg0.ts\r\n\
            \r\n\
            #EXTINF:4.0,titolo con URI=\"finto\"\r\n\
            /altro/seg1.ts\r\n";
        let out = rewrite(text, "https://tv.it/hls/v.m3u8", &net);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "#EXTM3U");
        assert_eq!(lines[1], "#EXT-X-KEY:METHOD=AES-128,URI=\"file:nico/0.bin\",IV=0x01");
        assert_eq!(lines[2], "#EXT-X-MAP:URI=\"file:nico/1.mp4\"");
        assert_eq!(lines[3], "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"Italiano\",URI=\"file:nico/2.m3u8\"");
        assert_eq!(lines[4], "#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"skd://drm\"", "il DRM resta com'e'");
        assert_eq!(lines[6], "file:nico/3.ts");
        assert_eq!(lines[8], "#EXTINF:4.0,titolo con URI=\"finto\"", "nel titolo non e' un attributo");
        assert_eq!(lines[9], "file:nico/4.ts");
        assert_eq!(net.url("file:nico/0.bin").as_deref(), Some("https://tv.it/hls/chiave.bin"));
        assert_eq!(net.url("file:nico/2.m3u8").as_deref(), Some("https://cdn.it/a.m3u8"));
        assert_eq!(net.url("file:nico/4.ts").as_deref(), Some("https://tv.it/altro/seg1.ts"));
    }

    #[test]
    fn i_segmenti_cifrati() {
        // l'esempio della crate cbc
        let (key, iv) = ([0x42; 16], [0x24; 16]);
        let cipher =
            hex("c7fe247ef97b21f07cbdd26cb5d346bfd27867cb00d9486723e159978fb9a5f914cfb228a710de4171e396e7b6cf859e");
        assert_eq!(decrypt(cipher, key, iv).unwrap(), b"hello world! this is my plaintext.");
        assert!(decrypt(vec![1; 32], key, iv).is_err(), "riempimento sbagliato");
        assert_eq!(hex16("0x000102030405060708090a0b0c0d0e0f"), Some(std::array::from_fn(|i| i as u8)));
        assert_eq!(hex16("1234"), None);
        assert_eq!(total("bytes 0-99/1234"), Some(1234));
        assert_eq!(total("bytes 0-99/*"), None);
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
    }

    /// Un server HTTP per le prove, su 127.0.0.1: i file di `dir`, con i
    /// pezzi (Range) se `ranges`. Torna l'indirizzo di base.
    pub fn server(dir: PathBuf, ranges: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let _ = serve(&dir, ranges, stream);
                });
            }
        });
        base
    }

    fn serve(dir: &Path, ranges: bool, mut stream: std::net::TcpStream) -> std::io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        let first = lines.next().transpose()?.unwrap_or_default();
        let mut range = None;
        for line in lines {
            let line = line?;
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                let (a, b) = v.split_once('-').unwrap_or((v, ""));
                range = Some((a.trim().parse::<u64>().unwrap_or(0), b.trim().parse::<u64>().ok()));
            }
        }
        let path = first.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/');
        let path = path.split('?').next().unwrap_or("");
        // un rimando, per provare che le playlist si leggono da dove si arriva
        if let Some(rest) = path.strip_prefix("rimando/") {
            let head =
                format!("HTTP/1.1 302 Found\r\nLocation: /{rest}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return stream.write_all(head.as_bytes());
        }
        let Ok(data) = std::fs::read(dir.join(path)) else {
            return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        };
        let len = data.len() as u64;
        let (status, body, extra) = match range.filter(|_| ranges) {
            Some((a, b)) if a < len => {
                let b = b.unwrap_or(len - 1).min(len - 1);
                let part = &data[a as usize..=b as usize];
                ("206 Partial Content", part, format!("Content-Range: bytes {a}-{b}/{len}\r\n"))
            }
            _ => ("200 OK", &data[..], String::new()),
        };
        let accept = if ranges { "Accept-Ranges: bytes\r\n" } else { "" };
        let head =
            format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}{accept}Connection: close\r\n\r\n", body.len());
        stream.write_all(head.as_bytes())?;
        stream.write_all(body)
    }

    /// Una cartella con `dati.bin`: due mega di byte che si riconoscono.
    fn data_dir(name: &str) -> (PathBuf, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("nicovideo-rete-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data: Vec<u8> = (0..2_000_000u32).map(|i| (i.wrapping_mul(7) ^ (i >> 9)) as u8).collect();
        std::fs::write(dir.join("dati.bin"), &data).unwrap();
        (dir, data)
    }

    /// Legge `n` byte (meno solo alla fine).
    fn take(r: &mut Reader, n: usize) -> Vec<u8> {
        let mut out = vec![0; n];
        let mut got = 0;
        while got < n {
            match r.read(&mut out[got..]).ok().unwrap() {
                0 => break,
                k => got += k,
            }
        }
        out.truncate(got);
        out
    }

    #[test]
    fn scaricare_e_saltare() {
        let Some(ff) = crate::ffmpeg::tests::ffmpeg() else { return };
        let (dir, data) = data_dir("salti");
        for ranges in [true, false] {
            let base = server(dir.clone(), ranges);
            let net = Net::new(ff, Arc::default());
            let mut r = Reader::open(&net, &format!("{base}dati.bin"), 0, None, None).unwrap();
            assert_eq!((r.len(), r.seekable()), (Some(data.len() as u64), ranges));
            assert_eq!(take(&mut r, 1000), &data[..1000]);
            // dentro il pezzo che si ha, anche indietro
            r.seek(10).ok().unwrap();
            assert_eq!(take(&mut r, 100), &data[10..110]);
            // poco avanti: si legge e si butta, anche senza i pezzi
            r.seek(300_000).ok().unwrap();
            assert_eq!(take(&mut r, 100_000), &data[300_000..400_000]);
            // indietro o lontano: una richiesta nuova, solo con i pezzi
            assert_eq!(r.seek(5).is_ok(), ranges);
            assert_eq!(r.seek(1_900_000).is_ok(), ranges);
            if ranges {
                assert_eq!(take(&mut r, 200_000), &data[1_900_000..], "fino alla fine");
                assert_eq!(r.len(), Some(data.len() as u64), "la lunghezza resta quella");
            }
        }
        // un pezzo solo (EXT-X-BYTERANGE), da un rimando; un indirizzo che non c'e'
        let base = server(dir.clone(), true);
        let net = Net::new(ff, Arc::default());
        let mut r = Reader::open(&net, &format!("{base}rimando/dati.bin"), 100, Some(150), None).unwrap();
        assert_eq!(take(&mut r, 1000), &data[100..150]);
        let missing = Reader::open(&net, &format!("{base}niente.bin"), 0, None, None).err().unwrap();
        assert!(missing.ends_with("HTTP 404"), "{missing}");
        // senza i pezzi, un pezzo in mezzo si raggiunge leggendo
        let base = server(dir.clone(), false);
        let mut r = Reader::open(&net, &format!("{base}dati.bin"), 1_000_000, Some(1_000_010), None).unwrap();
        assert_eq!(take(&mut r, 100), &data[1_000_000..1_000_010]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn chi_legge_si_ferma_subito() {
        let Some(ff) = crate::ffmpeg::tests::ffmpeg() else { return };
        // un server che accetta e non risponde mai
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/muto.mp4", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let _held: Vec<_> = listener.incoming().take(4).collect();
            std::thread::sleep(Duration::from_secs(60));
        });
        let stop = Arc::new(AtomicBool::new(false));
        let net = Net::new(ff, stop.clone());
        let later = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        let start = std::time::Instant::now();
        let err = Reader::open(&net, &url, 0, None, None).err().unwrap();
        assert_eq!(err, STOPPED);
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        later.join().unwrap();
    }
}
