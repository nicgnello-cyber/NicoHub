//! NicoVideo: il lettore video delle app Nico. Apre quasi tutto (FFmpeg, nella
//! versione snella fatta da rust/ffmpeg.sh, caricato mentre gira), decodifica
//! sulla scheda video dove si puo' e se no su tutti i processori, e la scheda
//! video porta i fotogrammi in RGB e li ridimensiona. L'audio va con l'uscita
//! del sistema, e il video lo segue.
//!
//! Le parti, tutte provate senza finestra:
//! - ffmpeg: le librerie di FFmpeg, caricate dalla loro cartella;
//! - cartella: la cartella come playlist, il video prima e quello dopo;
//! - media: un file aperto, i decodificatori, i pacchetti, i fotogrammi;
//! - av1: l'AV1 col processore (rav1d), dove la scheda video non lo sa;
//! - hardware: la decodifica sulla scheda video (D3D11VA, VideoToolbox, Vulkan);
//! - memoria: il volume e dove si era arrivati, da una volta all'altra;
//! - fotogramma: il fotogramma pronto per la scheda video;
//! - luce: l'HDR (PQ, HLG) e i colori larghi su uno schermo normale;
//! - motore: la riproduzione, con i suoi thread, i salti, la fine;
//! - orologio: il tempo del video, che segue l'audio;
//! - rete: i video in rete (http, https, HLS), scaricati in Rust per FFmpeg;
//! - suono e ricampiona: l'uscita audio e il formato che vuole;
//! - velocita: l'audio piu' veloce o piu' lento senza cambiare l'altezza;
//! - schermo: il video sulla scheda video (YUV in RGB, la luce, il
//!   deinterlacciamento e il ridimensionamento, in WGSL);
//! - sottotitoli: le battute, dentro il file o in un file accanto;
//! - stato e ui: i controlli, e dove si clicca.
//!
//! La finestra (winit e la scheda video) sta nell'eseguibile, in finestra.rs.

pub mod av1;
pub mod cartella;
pub mod ffmpeg;
pub mod fotogramma;
pub mod hardware;
pub mod luce;
pub mod media;
pub mod memoria;
pub mod motore;
pub mod orologio;
pub mod rete;
pub mod ricampiona;
pub mod schermo;
pub mod sottotitoli;
pub mod stato;
pub mod suono;
pub mod ui;
pub mod velocita;
