//! L'orologio del video: a che secondo del video si e' adesso. Va con il
//! tempo vero, fermo in pausa; quando c'e' l'audio segue lui, perche' e'
//! quello che si sente: un fotogramma in anticipo o in ritardo si nota meno
//! di un suono che salta. Senza audio (o finito prima del video) va da solo.

use std::time::{Duration, Instant};

/// Oltre questo scarto dall'audio l'orologio salta (dopo un salto nel video,
/// o se il suono si e' fermato); sotto, lo si avvicina piano.
const JUMP: f64 = 0.25;
/// Quanta parte dello scarto si recupera a ogni passo: piano, senza scatti.
const PULL: f64 = 0.1;

#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Il tempo del video in `at`.
    base: f64,
    at: Instant,
    running: bool,
    /// Secondi di video per secondo vero (la velocita').
    rate: f64,
}

impl Clock {
    /// Fermo all'inizio.
    pub fn new(now: Instant) -> Clock {
        Clock { base: 0.0, at: now, running: false, rate: 1.0 }
    }

    /// Il tempo del video in `now`, in secondi.
    pub fn time(&self, now: Instant) -> f64 {
        if self.running {
            self.base + now.saturating_duration_since(self.at).as_secs_f64() * self.rate
        } else {
            self.base
        }
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Va a `time` (un salto nel video).
    pub fn set(&mut self, time: f64, now: Instant) {
        self.base = time;
        self.at = now;
    }

    /// Un'altra velocita', dal tempo in cui e'.
    pub fn set_rate(&mut self, rate: f64, now: Instant) {
        self.base = self.time(now);
        self.at = now;
        self.rate = rate;
    }

    /// Parte o si ferma, dal tempo in cui e'.
    pub fn run(&mut self, on: bool, now: Instant) {
        if on != self.running {
            self.base = self.time(now);
            self.at = now;
            self.running = on;
        }
    }

    /// Segue l'audio, che in `now` e' al tempo `audio`.
    pub fn follow(&mut self, audio: f64, now: Instant) {
        let gap = audio - self.time(now);
        if gap.abs() > JUMP {
            self.set(audio, now);
        } else {
            self.set(self.time(now) + gap * PULL, now);
        }
    }

    /// Quando l'orologio arriva a `time` (se va); subito se e' gia' passato.
    pub fn when(&self, time: f64, now: Instant) -> Option<Instant> {
        self.running.then(|| now + Duration::from_secs_f64(((time - self.time(now)) / self.rate).clamp(0.0, 3600.0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn va_e_si_ferma() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        assert_eq!(c.time(t0 + ms(500)), 0.0, "fermo all'inizio");
        c.run(true, t0);
        assert!((c.time(t0 + ms(500)) - 0.5).abs() < 1e-9);
        c.run(false, t0 + ms(500));
        assert!((c.time(t0 + ms(2000)) - 0.5).abs() < 1e-9, "in pausa non va");
        c.run(true, t0 + ms(2000));
        assert!((c.time(t0 + ms(2250)) - 0.75).abs() < 1e-9);
        c.set(10.0, t0 + ms(2250));
        assert!((c.time(t0 + ms(2350)) - 10.1).abs() < 1e-9, "dopo un salto");
    }

    #[test]
    fn segue_l_audio() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        c.run(true, t0);
        // l'audio e' 20 ms avanti: ci si avvicina piano
        c.follow(1.020, t0 + ms(1000));
        let t = c.time(t0 + ms(1000));
        assert!(t > 1.0 && t < 1.020, "{t}");
        // l'audio e' un secondo avanti (un salto): subito
        c.follow(2.5, t0 + ms(1000));
        assert!((c.time(t0 + ms(1000)) - 2.5).abs() < 1e-9);
    }

    #[test]
    fn a_un_altra_velocita() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        c.run(true, t0);
        c.set_rate(2.0, t0 + ms(1000));
        assert!((c.time(t0 + ms(1500)) - 2.0).abs() < 1e-9, "un secondo, poi mezzo al doppio");
        assert_eq!(c.when(2.5, t0 + ms(1500)), Some(t0 + ms(1750)), "mezzo secondo di video: un quarto vero");
    }

    #[test]
    fn quando_mostrare_il_prossimo() {
        let t0 = Instant::now();
        let mut c = Clock::new(t0);
        assert_eq!(c.when(1.0, t0), None, "fermo: mai");
        c.run(true, t0);
        assert_eq!(c.when(0.04, t0), Some(t0 + ms(40)));
        assert_eq!(c.when(-1.0, t0), Some(t0), "gia' passato: subito");
    }
}
