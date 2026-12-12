//! Gli scatti di NicoVideo: i fotogrammi veri dei video di prova
//! (crates/nicovideo/prove), decodificati da FFmpeg e convertiti dalla
//! scheda video come nell'app, con l'interfaccia sopra in ogni stato. Senza
//! FFmpeg (rust/ffmpeg.sh) solo gli scatti senza video. Il tema e' quello
//! scelto con --tema.
//!
//! In piu' due controlli: lo stesso fotogramma con U e V alternati (NV12,
//! P010, come li da' la decodifica sulla scheda video) deve venire uguale a
//! quello a piani separati; e i fotogrammi HDR (PQ, HLG) disegnati dalla
//! scheda video come li calcola il processore (luce.rs). Se no, gli scatti
//! si fermano con un errore.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fumetto_render::{OFFSCREEN_FORMAT, Overlay, Pass, Renderer, wgpu};
use nico_aspetto::Aspetto;
use nico_aspetto::lingua::t;
use nicovideo::ffmpeg::AVPixelFormat;
use nicovideo::fotogramma::{Picture, Plane, Scaler, convert};
use nicovideo::luce;
use nicovideo::media::Chapter;
use nicovideo::media::first_frame;
use nicovideo::motore::{OpenError, Player, Sound, Trouble};
use nicovideo::schermo::{Screen, yuv_to_rgb};
use nicovideo::sottotitoli::{Bitmap, language_name};
use nicovideo::stato::{Action, Ui, speed_text};
use nicovideo::ui::{self, Status, Tracks, View};

/// Un sottotitolo a immagini finto, come quelli dei Blu-ray: una fascia
/// scura mezza trasparente con due "righe" bianche, in basso al centro di
/// una tela `w` x `h`.
fn subtitle_image(w: u32, h: u32) -> Bitmap {
    let (bw, bh) = (w * 5 / 8, h / 6);
    let mut rgba = Vec::with_capacity((bw * bh * 4) as usize);
    for y in 0..bh {
        for x in 0..bw {
            let line = (y == bh / 3 || y == bh / 3 + 1 || y == 2 * bh / 3 || y == 2 * bh / 3 + 1)
                && x > bw / 10
                && x < bw - bw / 10;
            rgba.extend_from_slice(if line { &[255, 255, 255, 255] } else { &[0, 0, 0, 150] });
        }
    }
    Bitmap { x: (w - bw) / 2, y: h - bh - h / 12, width: bw, height: bh, rgba, canvas: (w, h) }
}

/// Un video di prova.
fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../nicovideo/prove").join(name)
}

struct Studio<'a> {
    renderer: &'a Renderer,
    device: wgpu::Device,
    queue: wgpu::Queue,
    overlay: Overlay,
    screen: Screen,
    out: &'a Path,
    size: (u32, u32),
    scale: f32,
}

impl Studio<'_> {
    fn view(&self, ui: &Ui) -> View {
        View { size: (self.size.0 as f32, self.size.1 as f32), scale: self.scale * ui.look.scale() }
    }

    /// Il fotogramma di `name` al secondo `at`, sulla scheda video; torna la
    /// durata del video.
    fn frame(&mut self, name: &str, at: f64) -> Result<Option<f64>, String> {
        // un altro video, come nell'app
        self.screen.clear();
        let now = Instant::now();
        let mut player = Player::open(&sample(name), Sound::Off).map_err(|e| format!("{name}: {e}"))?;
        player.seek(at, now);
        let start = Instant::now();
        loop {
            let tick = player.tick(now);
            if tick.changed && player.picture().is_some_and(|p| p.time >= at - 0.001) {
                break;
            }
            if start.elapsed() > Duration::from_secs(10) {
                return Err(format!("{name}: nessun fotogramma a {at} s"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.screen.upload(&self.device, &self.queue, player.picture().expect("appena arrivato"));
        Ok(player.info.duration)
    }

    /// Il primo fotogramma di `name` sulla scheda video: cosi' com'e', o
    /// convertito in `format` (come lo darebbe la decodifica sulla scheda).
    fn first(&mut self, name: &str, format: Option<AVPixelFormat::Type>) -> Result<Picture, String> {
        let ff = nicovideo::ffmpeg::get()?;
        let (frame, time) = first_frame(ff, &sample(name))?;
        let frame = match format {
            Some(f) => convert(ff, &frame, f)?,
            None => frame,
        };
        let picture = Picture::new(ff, frame, time, &mut Scaler::new(ff))?;
        self.screen.clear();
        self.screen.upload(&self.device, &self.queue, &picture);
        Ok(picture)
    }

    /// L'interfaccia sopra il video, in RGBA.
    fn render(&mut self, name: &str, ui: &Ui, status: Status, controls: bool) -> Vec<u8> {
        let view = self.view(ui);
        let drawn = ui::draw(ui, status, view, controls, &mut self.overlay);
        let (size, overlay, screen, queue) = (self.size, &mut self.overlay, &self.screen, &self.queue);
        let area = [0.0, 0.0, size.0 as f32, size.1 as f32];
        self.renderer.render_to_rgba_with(size, &[], Pass::PLAIN, |encoder, target| {
            screen.draw(queue, encoder, target, size, area);
            if let Err(e) = overlay.draw(encoder, target, size, &drawn.scene) {
                eprintln!("{name}: {e}");
            }
        })
    }

    fn shot(&mut self, name: &str, ui: &Ui, status: Status, controls: bool) -> Result<(), String> {
        let rgba = self.render(name, ui, status, controls);
        crate::save(&self.out.join(format!("{name}.png")), &rgba, self.size.0, self.size.1)?;
        println!("{name}.png");
        Ok(())
    }

    /// Il primo fotogramma di `name` con U e V alternati (`format`) deve
    /// venire come quello a piani separati: al piu' un passo di differenza.
    fn same_as_planar(&mut self, ui: &Ui, name: &str, format: AVPixelFormat::Type) -> Result<(), String> {
        // solo il video: nessun controllo sopra
        let still = Status { title: Some(name), ..Status::default() };
        self.first(name, None)?;
        let planar = self.render(name, ui, still, false);
        self.first(name, Some(format))?;
        let interleaved = self.render(name, ui, still, false);
        let worst = planar.iter().zip(&interleaved).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        if worst > 1 {
            return Err(format!("{name}: con U e V alternati (formato {format}) i colori cambiano di {worst}"));
        }
        println!("{name}: U e V alternati come i piani (formato {format}, differenza {worst})");
        Ok(())
    }

    /// Il primo fotogramma di `name` (a piani separati), disegnato senza
    /// ingrandire, deve venire come lo stesso conto fatto col processore:
    /// la matrice, i colori fra un campione e l'altro (bilineari, come la
    /// scheda), poi la luce (luce::to_display). Al piu' `LIGHT_TOLERANCE`
    /// passi di differenza.
    fn light_like_cpu(&mut self, name: &str) -> Result<(), String> {
        let pic = self.first(name, None)?;
        if pic.planes != 3 {
            return Err(format!("{name}: serve un video a piani separati"));
        }
        if pic.bytes == 2 && !self.screen.sixteen() {
            println!("{name}: niente texture a 16 bit, niente confronto della luce");
            return Ok(());
        }
        let (w, h) = (pic.width, pic.height);
        let (size, screen, queue) = (self.size, &self.screen, &self.queue);
        let gpu = self.renderer.render_to_rgba_with(size, &[], Pass::PLAIN, |encoder, target| {
            screen.draw(queue, encoder, target, size, [0.0, 0.0, w as f32, h as f32]);
        });
        let max = ((1u32 << pic.color.bits) - 1) as f32;
        let read = |plane: &Plane, x: u32, y: u32| {
            let i = y as usize * plane.stride + (x * pic.bytes as u32) as usize;
            let v = if pic.bytes == 2 {
                u16::from_le_bytes([plane.data[i], plane.data[i + 1]])
            } else {
                plane.data[i] as u16
            };
            (v >> pic.shift) as f32 / max
        };
        // come il filtro bilineare della scheda, al centro del pixel
        let chroma = |plane: &Plane, x: u32, y: u32| {
            let (sw, sh) = pic.chroma_shift;
            let at = |p: u32, shift: u8, n: u32| {
                ((p as f32 + 0.5) / (1u32 << shift) as f32 - 0.5).clamp(0.0, (n - 1) as f32)
            };
            let (cx, cy) = (at(x, sw, plane.width), at(y, sh, plane.height));
            let (x0, y0) = (cx.floor() as u32, cy.floor() as u32);
            let (x1, y1) = ((x0 + 1).min(plane.width - 1), (y0 + 1).min(plane.height - 1));
            let (fx, fy) = (cx - x0 as f32, cy - y0 as f32);
            let top = read(plane, x0, y0) * (1.0 - fx) + read(plane, x1, y0) * fx;
            let bottom = read(plane, x0, y1) * (1.0 - fx) + read(plane, x1, y1) * fx;
            top * (1.0 - fy) + bottom * fy
        };
        let rows = yuv_to_rgb(pic.color, false, 0, false);
        let peak = pic.light.peak.unwrap_or(luce::PEAK);
        let (luma, u, v) = (pic.plane(0), pic.plane(1), pic.plane(2));
        let mut worst = 0u8;
        let mut total = 0u64;
        for y in 0..h {
            for x in 0..w {
                let yuv = [read(&luma, x, y), chroma(&u, x, y), chroma(&v, x, y), 1.0];
                let rgb = rows.map(|r| r.iter().zip(yuv).map(|(k, c)| k * c).sum::<f32>());
                let want = luce::to_display(rgb, pic.light, peak);
                let at = ((y * size.0 + x) * 4) as usize;
                for (c, want) in want.iter().enumerate() {
                    let diff = gpu[at + c].abs_diff((want * 255.0).round() as u8);
                    worst = worst.max(diff);
                    total += diff as u64;
                }
            }
        }
        let mean = total as f64 / (w * h * 3) as f64;
        if worst > LIGHT_TOLERANCE {
            return Err(format!(
                "{name}: la scheda video e il processore danno colori diversi di {worst} (media {mean:.2})"
            ));
        }
        println!("{name}: luce come col processore ({:?}, differenza {worst}, media {mean:.2})", pic.light.transfer);
        Ok(())
    }
}

/// La differenza massima fra la scheda video e il processore sui fotogrammi
/// HDR, in passi su 255 (i conti a virgola mobile non sono identici).
const LIGHT_TOLERANCE: u8 = 3;

pub fn video(out: &Path, size: (u32, u32), scale: f32, power: wgpu::PowerPreference) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let (gpu, renderer) = crate::gpu(power)?;
    let overlay = Overlay::new(&gpu, OFFSCREEN_FORMAT);
    let screen = Screen::new(&gpu.device, OFFSCREEN_FORMAT);
    let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
    let mut studio = Studio { renderer: &renderer, device, queue, overlay, screen, out, size, scale };
    let look = Aspetto { theme: nico_stile::theme(), ui_size: 100 };
    let ui = |now| Ui::new(look, now);
    let now = Instant::now();

    // senza video: l'invito ad aprirne uno (il mouse sopra il tasto)
    let mut u = ui(now);
    u.hover = Some(Action::Open);
    studio.shot("video-vuoto", &u, Status::default(), true)?;
    let missing = OpenError::new(Trouble::NoFfmpeg, "libavutil.so.61 non c'e'");
    studio.shot("video-senza-ffmpeg", &ui(now), Status { problem: Some(&missing), ..Status::default() }, true)?;
    if let Err(e) = nicovideo::ffmpeg::get() {
        println!("FFmpeg non c'e' ({e}): niente scatti con il video (rust/ffmpeg.sh)");
        return Ok(());
    }

    // in pausa a un secondo, con i controlli
    let duration = studio.frame("prova.mp4", 1.0)?;
    let paused = Status { title: Some("Il porto di notte.mp4"), position: 1.0, duration, ..Status::default() };
    let mut u = ui(now);
    u.hover = Some(Action::PlayPause);
    studio.shot("video-pausa", &u, paused, true)?;
    // guardando: il mouse sulla barra del tempo dice dove si salterebbe
    let playing = Status { playing: true, ..paused };
    let mut u = ui(now);
    u.volume = 0.6;
    let view = studio.view(&u);
    let bar = ui::draw(&u, playing, view, true, &mut studio.overlay).seek.ok_or("la barra del tempo")?;
    u.hover = Some(Action::Seek);
    u.mouse = Some((bar[0] + bar[2] * 0.7, bar[1] + bar[3] / 2.0));
    studio.shot("video-barra", &u, playing, true)?;
    // guardando, col mouse fermo: solo il video
    studio.shot("video-guardando", &ui(now), playing, false)?;
    // zittito, con l'interfaccia piu' grande
    let mut u = ui(now);
    u.muted = true;
    u.look.ui_size = 130;
    studio.shot("video-130", &u, paused, true)?;
    // i sottotitoli a testo, guardando: in basso, senza controlli
    let said = "Ciao, sono un sottotitolo\nsu due righe";
    studio.shot("video-sottotitoli", &ui(now), Status { subtitles: Some(said), ..playing }, false)?;
    // il menu delle tracce, aperto sopra il suo tasto, coi sottotitoli sopra la barra
    let (ita, eng) = (language_name("ita").unwrap_or("ita"), language_name("eng").unwrap_or("eng"));
    let audio = [ita.to_owned(), format!("{eng} · Originale")];
    let subtitles = [ita.to_owned(), format!("{eng} · {}", language_name("forced").unwrap_or("forced"))];
    let tracks = Tracks { audio: &audio, audio_on: Some(1), subtitles: &subtitles, subtitles_on: Some(0) };
    let mut u = ui(now);
    u.menu = true;
    u.hover = Some(Action::Subtitles(Some(1)));
    let open = Status { tracks: Some(tracks), subtitles: Some(said), ..paused };
    studio.shot("video-tracce", &u, open, true)?;
    // una cartella di episodi, a una volta e mezza, con i capitoli: il mouse
    // sulla barra dice il tempo e il capitolo; in alto il messaggio
    let chapters = [
        Chapter { start: 0.0, title: Some("Prologo".into()) },
        Chapter { start: 0.6, title: Some("Il porto".into()) },
        Chapter { start: 1.4, title: Some("Titoli di coda".into()) },
    ];
    let said = format!("{} {}", t("Velocità", "Speed"), speed_text(1.5));
    let rich = Status { speed: 1.5, chapters: &chapters, neighbours: (true, true), message: Some(&said), ..playing };
    let mut u = ui(now);
    let view = studio.view(&u);
    let bar = ui::draw(&u, rich, view, true, &mut studio.overlay).seek.ok_or("la barra del tempo")?;
    u.hover = Some(Action::Seek);
    u.mouse = Some((bar[0] + bar[2] * 0.4, bar[1] + bar[3] / 2.0));
    studio.shot("video-capitoli", &u, rich, true)?;
    // a immagini (Blu-ray, DVD): sulla tela del video, con la trasparenza
    let image = subtitle_image(320, 180);
    studio.screen.set_images(&studio.device, &studio.queue, &[&image]);
    studio.shot("video-sottotitoli-immagine", &ui(now), playing, false)?;
    studio.screen.set_images(&studio.device, &studio.queue, &[]);
    // HEVC a 10 bit (le texture a 16 bit)
    let duration = studio.frame("prova-10bit.mkv", 0.5)?;
    let ten = Status { title: Some("prova-10bit.mkv"), position: 0.5, duration, ..Status::default() };
    studio.shot("video-10bit", &ui(now), ten, true)?;
    // AV1 (rav1d)
    let duration = studio.frame("prova-av1.mp4", 1.0)?;
    let av1 = Status { title: Some("prova-av1.mp4"), duration, ..paused };
    studio.shot("video-av1", &ui(now), av1, true)?;
    // HDR su uno schermo normale: HDR10 (PQ, fino a 1000 nit) e HLG; accanto
    // lo stesso video normale, per confronto
    for (shot, name) in
        [("video-hdr-pq", "prova-pq.mkv"), ("video-hdr-hlg", "prova-hlg.mkv"), ("video-sdr", "prova-sdr.mkv")]
    {
        let duration = studio.frame(name, 0.5)?;
        let still = Status { title: Some(name), position: 0.5, duration, ..Status::default() };
        studio.shot(shot, &ui(now), still, false)?;
    }
    // interlacciato: la seconda meta' del fotogramma di 0,48 s, a 0,50
    let duration = studio.frame("prova-interlacciato.mkv", 0.5)?;
    let still = Status { title: Some("prova-interlacciato.mkv"), position: 0.5, duration, ..Status::default() };
    studio.shot("video-interlacciato", &ui(now), still, false)?;
    // un video che non si apre
    studio.screen.clear();
    let broken = OpenError::new(Trouble::Unreadable, "Invalid data found when processing input");
    let broken = Status { problem: Some(&broken), ..paused };
    let mut u = ui(now);
    u.hover = Some(Action::Open);
    studio.shot("video-errore", &u, broken, true)?;
    // in rete: un video che si apre, e uno che non arriva
    let opening = Status { opening: Some("Il porto.mp4 \u{b7} example.com"), ..Status::default() };
    studio.shot("video-rete-apertura", &ui(now), opening, true)?;
    let down = OpenError::new(Trouble::Network, "https://example.com/live/master.m3u8: HTTP 404");
    let mut u = ui(now);
    u.hover = Some(Action::Open);
    studio.shot("video-rete-errore", &u, Status { problem: Some(&down), ..Status::default() }, true)?;
    // solo audio
    let audio = Status { title: Some("Concerto.flac"), position: 83.0, duration: Some(312.0), ..playing };
    studio.shot("video-audio", &ui(now), Status { audio_only: true, ..audio }, true)?;

    // come dalla decodifica sulla scheda video: NV12 e P010
    studio.same_as_planar(&ui(now), "prova.mp4", AVPixelFormat::AV_PIX_FMT_NV12)?;
    studio.same_as_planar(&ui(now), "prova-10bit.mkv", AVPixelFormat::AV_PIX_FMT_P010LE)?;
    // la luce, come col processore
    for name in ["prova-pq.mkv", "prova-hlg.mkv", "prova-sdr.mkv"] {
        studio.light_like_cpu(name)?;
    }
    Ok(())
}
