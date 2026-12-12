//! La velocita' dell'audio senza cambiarne l'altezza (WSOLA, come
//! SoundTouch): il suono si taglia in pezzi di 40 ms che si sovrappongono
//! di 8; per andare piu' veloci se ne salta un po' fra un pezzo e l'altro,
//! per andare piu' piano se ne ripete un po'. Ogni pezzo si sposta di poco
//! (al piu' 15 ms) dove somiglia di piu' alla fine del precedente, e i due
//! si sfumano uno nell'altro: niente scatti, e le voci restano voci.

/// Il pezzo, la sovrapposizione e quanto si cerca, in millisecondi.
const SEQUENCE_MS: u32 = 40;
const OVERLAP_MS: u32 = 8;
const SEEK_MS: u32 = 15;

/// Cambia la velocita' di un audio a canali intrecciati.
pub struct Stretch {
    channels: usize,
    rate: f64,
    speed: f64,
    /// In campioni per canale.
    sequence: usize,
    overlap: usize,
    seek: usize,
    /// Quello che e' arrivato e non si e' ancora usato, e il tempo (nel
    /// video) del suo primo campione.
    input: Vec<f32>,
    time: f64,
    /// Quanto resta da saltare (anche una parte di campione): quando arriva
    /// meno di quanto la velocita' vuole saltare, si salta dai prossimi.
    debt: f64,
    /// La fine del pezzo di prima, da sfumare nel prossimo.
    tail: Vec<f32>,
}

impl Stretch {
    pub fn new(channels: usize, rate: u32) -> Stretch {
        let ms = |n: u32| (rate * n / 1000).max(1) as usize;
        Stretch {
            channels: channels.max(1),
            rate: rate as f64,
            speed: 1.0,
            sequence: ms(SEQUENCE_MS),
            overlap: ms(OVERLAP_MS),
            seek: ms(SEEK_MS),
            input: Vec::new(),
            time: 0.0,
            debt: 0.0,
            tail: Vec::new(),
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Un'altra velocita' (1: com'e'); quello che aspettava si dimentica.
    pub fn set_speed(&mut self, speed: f64) {
        if speed != self.speed {
            self.speed = speed;
            self.reset();
        }
    }

    /// Dimentica cio' che aspettava (dopo un salto).
    pub fn reset(&mut self) {
        self.input.clear();
        self.tail.clear();
        self.debt = 0.0;
    }

    /// `samples`, che nel video cominciano a `time`, alla velocita' scelta:
    /// i campioni pronti e il tempo (nel video) del primo. A velocita' 1
    /// passano cosi' come sono.
    pub fn process(&mut self, samples: &[f32], time: f64) -> Option<(f64, Vec<f32>)> {
        if self.speed == 1.0 {
            return Some((time, samples.to_vec()));
        }
        if self.input.is_empty() {
            self.time = time;
        }
        self.input.extend_from_slice(samples);
        let ch = self.channels;
        // prima quello che si doveva saltare
        self.pay();
        let start = self.time;
        let mut out = Vec::new();
        while self.input.len() / ch >= self.seek + self.sequence {
            let offset = if self.tail.is_empty() { 0 } else { self.best_offset() };
            let at = offset * ch;
            let (o, s) = (self.overlap, self.sequence);
            // l'inizio del pezzo, sfumato nella fine del precedente
            if self.tail.is_empty() {
                out.extend_from_slice(&self.input[at..at + o * ch]);
            } else {
                for i in 0..o {
                    let w = i as f32 / o as f32;
                    for c in 0..ch {
                        out.push(self.tail[i * ch + c] * (1.0 - w) + self.input[at + i * ch + c] * w);
                    }
                }
            }
            // il resto, tranne la fine: quella va con il prossimo
            out.extend_from_slice(&self.input[at + o * ch..at + (s - o) * ch]);
            self.tail = self.input[at + (s - o) * ch..at + s * ch].to_vec();
            // avanti di quanto vuole la velocita' (dal punto previsto, non da
            // quello trovato: cosi' gli spostamenti non si sommano)
            self.debt += (s - o) as f64 * self.speed;
            self.pay();
        }
        (!out.is_empty()).then_some((start, out))
    }

    /// Salta quanto si deve, se c'e' (il resto alla prossima).
    fn pay(&mut self) {
        let whole = (self.debt.floor() as usize).min(self.input.len() / self.channels);
        self.input.drain(..whole * self.channels);
        self.time += whole as f64 / self.rate;
        self.debt -= whole as f64;
    }

    /// Dove, nei primi `seek` campioni di cio' che aspetta, il prossimo pezzo
    /// somiglia di piu' alla fine del precedente (correlazione normalizzata
    /// sul suono a un canale).
    fn best_offset(&self) -> usize {
        let ch = self.channels;
        let mono = |buf: &[f32], i: usize| buf[i * ch..(i + 1) * ch].iter().sum::<f32>();
        let tail: Vec<f32> = (0..self.overlap).map(|i| mono(&self.tail, i)).collect();
        let mut best = (f32::MIN, 0);
        for offset in 0..self.seek {
            let (mut corr, mut energy) = (0.0f32, 1e-9f32);
            // un campione su due: basta, e costa meta'
            for i in (0..self.overlap).step_by(2) {
                let v = mono(&self.input, offset + i);
                corr += tail[i] * v;
                energy += v * v;
            }
            let score = corr / energy.sqrt();
            if score > best.0 {
                best = (score, offset);
            }
        }
        best.1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un seno a `freq` Hz, per `seconds`, a due canali uguali.
    fn tone(freq: f64, seconds: f64, rate: u32) -> Vec<f32> {
        let n = (seconds * rate as f64) as usize;
        (0..n)
            .flat_map(|i| {
                let v = (2.0 * std::f64::consts::PI * freq * i as f64 / rate as f64).sin() as f32 * 0.5;
                [v, v]
            })
            .collect()
    }

    /// Tutto `input`, a pezzi di 20 ms come arriva dal decodificatore.
    fn run(stretch: &mut Stretch, input: &[f32], rate: u32) -> (Vec<f32>, Vec<f64>) {
        let step = (rate as usize / 50) * 2;
        let mut out = Vec::new();
        let mut times = Vec::new();
        for (k, piece) in input.chunks(step).enumerate() {
            if let Some((t, s)) = stretch.process(piece, (k * step / 2) as f64 / rate as f64) {
                times.push(t);
                out.extend(s);
            }
        }
        (out, times)
    }

    /// La frequenza, contando i passaggi per lo zero del primo canale.
    fn frequency(samples: &[f32], rate: u32) -> f64 {
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let crossings = left.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        crossings as f64 / (left.len() as f64 / rate as f64)
    }

    #[test]
    fn a_velocita_uno_passa_com_e() {
        let mut s = Stretch::new(2, 48_000);
        let input = tone(440.0, 0.1, 48_000);
        assert_eq!(s.process(&input, 3.0), Some((3.0, input.clone())));
    }

    #[test]
    fn piu_veloce_e_piu_piano_senza_cambiare_l_altezza() {
        let rate = 48_000;
        let input = tone(440.0, 3.0, rate);
        for speed in [0.5, 0.75, 1.5, 2.0] {
            let mut s = Stretch::new(2, rate);
            s.set_speed(speed);
            let (out, times) = run(&mut s, &input, rate);
            // la durata: quella di prima diviso la velocita' (meno quel che
            // resta in attesa alla fine: un pezzo, la ricerca e un salto,
            // meno di 0,12 s del video)
            let expected = input.len() as f64 / speed;
            let missing = expected - out.len() as f64;
            // (o un pezzo in piu': l'ultimo esce prima di aver saltato)
            let most = 0.12 * rate as f64 * 2.0 / speed;
            let least = -(SEQUENCE_MS as f64 / 1000.0 * rate as f64 * 2.0);
            assert!((least..most).contains(&missing), "a {speed}: {} su {expected}", out.len());
            // l'altezza: sempre 440 Hz
            let f = frequency(&out, rate);
            assert!((f - 440.0).abs() < 6.0, "a {speed} la nota e' {f} Hz");
            // i tempi nel video vanno avanti
            assert!(times.windows(2).all(|w| w[1] > w[0]), "a {speed}: {times:?}");
        }
    }

    #[test]
    fn un_salto_dimentica_cio_che_aspettava() {
        let mut s = Stretch::new(2, 48_000);
        s.set_speed(1.5);
        let _ = s.process(&tone(440.0, 0.02, 48_000), 0.0);
        assert!(!s.input.is_empty());
        s.reset();
        assert!(s.input.is_empty() && s.tail.is_empty());
        // il tempo riparte da quello dei campioni nuovi
        let (t, _) = s.process(&tone(440.0, 0.2, 48_000), 10.0).unwrap();
        assert_eq!(t, 10.0);
    }
}
