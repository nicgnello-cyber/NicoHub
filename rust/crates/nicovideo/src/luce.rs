//! La luce del video: come i numeri diventano luce (la curva), quanto sono
//! larghi i colori (i primari) e quanta luce c'e' al massimo.
//!
//! I video HDR (PQ, HLG) arrivano a 1000 nit e oltre; uno schermo normale
//! mostra il bianco della carta a 203 nit (BT.2408) e poco piu'. Le luci
//! forti si comprimono verso il bianco con la curva della BT.2390, che lascia
//! com'e' tutto quello che sta sotto (i visi, il cielo, le stanze); i colori
//! della BT.2020 si portano in quelli della BT.709. Il conto lo fa la scheda
//! video, pixel per pixel (schermo.rs); qui c'e' lo stesso conto per le
//! prove e per il probe, che li confronta.

/// Il bianco su uno schermo normale, in nit (BT.2408).
pub const WHITE: f32 = 203.0;
/// La luce massima di un video HDR che non la dice.
pub const PEAK: f32 = 1000.0;
/// La luce massima che la curva PQ sa dire.
const PQ_MAX: f32 = 10000.0;

// la curva PQ (SMPTE ST 2084)
const M1: f32 = 0.159_301_76;
const M2: f32 = 78.843_75;
const C1: f32 = 0.835_937_5;
const C2: f32 = 18.851_563;
const C3: f32 = 18.6875;

// la curva HLG (ARIB STD-B67, BT.2100)
const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;

/// La luminosita' (Y) dai colori della BT.2020, in luce lineare.
const LUMA_2020: [f32; 3] = [0.2627, 0.6780, 0.0593];

/// Dai primari della BT.2020 a quelli della BT.709, in luce lineare (righe).
const BT2020_TO_709: [[f32; 3]; 3] =
    [[1.660_491, -0.587_641, -0.072_85], [-0.124_55, 1.1329, -0.008_349], [-0.018_151, -0.100_579, 1.118_73]];

/// Come i numeri diventano luce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    /// Il video normale (BT.709, BT.1886, sRGB...).
    Sdr,
    /// HDR10 (SMPTE ST 2084): i numeri dicono i nit, fino a 10000.
    Pq,
    /// La TV in HDR: la luce della scena, che lo schermo adatta a se'.
    Hlg,
}

/// La luce del video.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub transfer: Transfer,
    /// I primari della BT.2020: colori piu' larghi di quelli di uno schermo
    /// normale.
    pub wide: bool,
    /// La luce massima che dice il video, in nit (MaxCLL, o quella dello
    /// schermo su cui e' stato fatto), se la dice.
    pub peak: Option<f32>,
}

impl Light {
    /// Il video normale.
    pub const SDR: Light = Light { transfer: Transfer::Sdr, wide: false, peak: None };

    /// La luce massima, se c'e', vale solo se e' un numero sopra lo zero
    /// (zero: non la si sa).
    pub fn new(transfer: Transfer, wide: bool, peak: Option<f32>) -> Light {
        Light { transfer, wide, peak: peak.filter(|p| p.is_finite() && *p > 0.0) }
    }

    /// Da mostrare cosi' com'e', senza conti sulla luce.
    pub fn plain(&self) -> bool {
        self.transfer == Transfer::Sdr && !self.wide
    }

    /// I numeri per la scheda video: la curva (0 normale, 1 PQ, 2 HLG), la
    /// luce massima in nit (fra il bianco e il massimo del PQ), 1 con i
    /// primari della BT.2020.
    pub fn params(&self, peak: f32) -> [f32; 4] {
        let transfer = match self.transfer {
            Transfer::Sdr => 0.0,
            Transfer::Pq => 1.0,
            Transfer::Hlg => 2.0,
        };
        [transfer, peak.clamp(WHITE, PQ_MAX), if self.wide { 1.0 } else { 0.0 }, 0.0]
    }
}

/// Da un valore PQ (fra 0 e 1) ai nit.
pub fn pq_to_nits(e: f32) -> f32 {
    let p = e.max(0.0).powf(1.0 / M2);
    PQ_MAX * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
}

/// Dai nit al valore PQ.
pub fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits.max(0.0) / PQ_MAX).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

/// Da R, G, B in HLG ai nit su uno schermo da 1000 nit (BT.2100: la luce
/// della scena, poi quella dello schermo con la gamma 1,2).
pub fn hlg_to_nits(rgb: [f32; 3]) -> [f32; 3] {
    let scene = rgb.map(|e| {
        let e = e.max(0.0);
        if e <= 0.5 { e * e / 3.0 } else { (((e - HLG_C) / HLG_A).exp() + HLG_B) / 12.0 }
    });
    let ys = dot(LUMA_2020, scene).max(1e-6);
    let gain = PEAK * ys.powf(0.2);
    scene.map(|s| s * gain)
}

/// La curva della BT.2390: porta i nit di un video che arriva a `peak` su
/// uno schermo che arriva al bianco, comprimendo solo le luci forti (nello
/// spazio del PQ, dove le differenze si vedono uguali).
pub fn eetf(nits: f32, peak: f32) -> f32 {
    let src = nits_to_pq(peak);
    let e = (nits_to_pq(nits) / src).min(1.0);
    let top = nits_to_pq(WHITE) / src;
    let knee = 1.5 * top - 0.5;
    if e <= knee {
        return nits.min(peak);
    }
    // spline di Hermite fra il ginocchio e il massimo
    let t = (e - knee) / (1.0 - knee);
    let (t2, t3) = (t * t, t * t * t);
    let out = (2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (-2.0 * t3 + 3.0 * t2) * top;
    pq_to_nits(out * src)
}

/// R', G', B' del video (fra 0 e 1, come escono dalla matrice) in R', G', B'
/// per uno schermo normale; `peak`: la luce massima del video in nit.
pub fn to_display(rgb: [f32; 3], light: Light, peak: f32) -> [f32; 3] {
    if light.plain() {
        return rgb.map(|v| v.clamp(0.0, 1.0));
    }
    let [transfer, peak, ..] = light.params(peak);
    let mut nits = match light.transfer {
        Transfer::Pq => rgb.map(pq_to_nits),
        Transfer::Hlg => hlg_to_nits(rgb),
        Transfer::Sdr => rgb.map(|v| v.max(0.0).powf(2.4) * WHITE),
    };
    if light.wide {
        nits = BT2020_TO_709.map(|row| dot(row, nits).max(0.0));
    }
    // le luci forti si comprimono sul valore piu' alto dei tre: il colore
    // resta quello
    let most = nits[0].max(nits[1]).max(nits[2]);
    if transfer > 0.5 && most > 0.0 {
        let gain = eetf(most, peak) / most;
        nits = nits.map(|n| n * gain);
    }
    nits.map(|n| (n / WHITE).clamp(0.0, 1.0).powf(1.0 / 2.4))
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Lo stesso conto, in WGSL, per il programma della scheda video: la luce
/// massima in `light.y`, la curva in `light.x`, i primari larghi in `light.z`.
pub const WGSL: &str = r#"
const M1: f32 = 0.15930176;
const M2: f32 = 78.84375;
const C1: f32 = 0.8359375;
const C2: f32 = 18.851563;
const C3: f32 = 18.6875;
const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.5599107;
const WHITE: f32 = 203.0;
const PQ_MAX: f32 = 10000.0;
const LUMA_2020: vec3<f32> = vec3<f32>(0.2627, 0.6780, 0.0593);

fn pq_to_nits(e: vec3<f32>) -> vec3<f32> {
    let p = pow(max(e, vec3<f32>(0.0)), vec3<f32>(1.0 / M2));
    return PQ_MAX * pow(max(p - C1, vec3<f32>(0.0)) / (C2 - C3 * p), vec3<f32>(1.0 / M1));
}

fn nits_to_pq(nits: f32) -> f32 {
    let y = pow(max(nits, 0.0) / PQ_MAX, M1);
    return pow((C1 + C2 * y) / (1.0 + C3 * y), M2);
}

fn hlg_to_nits(e: vec3<f32>) -> vec3<f32> {
    let c = max(e, vec3<f32>(0.0));
    let low = c * c / 3.0;
    let high = (exp((c - HLG_C) / HLG_A) + HLG_B) / 12.0;
    let scene = select(high, low, c <= vec3<f32>(0.5));
    let ys = max(dot(LUMA_2020, scene), 1e-6);
    return scene * (1000.0 * pow(ys, 0.2));
}

fn eetf(nits: f32, peak: f32) -> f32 {
    let src = nits_to_pq(peak);
    let e = min(nits_to_pq(nits) / src, 1.0);
    let top = nits_to_pq(WHITE) / src;
    let knee = 1.5 * top - 0.5;
    if e <= knee {
        return min(nits, peak);
    }
    let t = (e - knee) / (1.0 - knee);
    let t2 = t * t;
    let t3 = t2 * t;
    let out = (2.0 * t3 - 3.0 * t2 + 1.0) * knee + (t3 - 2.0 * t2 + t) * (1.0 - knee) + (-2.0 * t3 + 3.0 * t2) * top;
    return pq_to_nits(vec3<f32>(out * src)).x;
}

fn to_display(rgb: vec3<f32>, light: vec4<f32>) -> vec3<f32> {
    var nits: vec3<f32>;
    if light.x > 1.5 {
        nits = hlg_to_nits(rgb);
    } else if light.x > 0.5 {
        nits = pq_to_nits(rgb);
    } else {
        nits = pow(max(rgb, vec3<f32>(0.0)), vec3<f32>(2.4)) * WHITE;
    }
    if light.z > 0.5 {
        // dai primari della BT.2020 a quelli della BT.709 (per colonne)
        let m = mat3x3<f32>(
            vec3<f32>(1.660491, -0.124550, -0.018151),
            vec3<f32>(-0.587641, 1.132900, -0.100579),
            vec3<f32>(-0.072850, -0.008349, 1.118730),
        );
        nits = max(m * nits, vec3<f32>(0.0));
    }
    let most = max(nits.r, max(nits.g, nits.b));
    if light.x > 0.5 && most > 0.0 {
        nits = nits * (eetf(most, light.y) / most);
    }
    return pow(clamp(nits / WHITE, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.4));
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn la_curva_pq() {
        // valori noti della ST 2084
        assert!(near(pq_to_nits(0.0), 0.0, 1e-6));
        assert!(near(pq_to_nits(1.0), 10000.0, 0.5));
        assert!(near(pq_to_nits(0.5081), 100.0, 0.5));
        assert!(near(pq_to_nits(0.5806), 203.0, 1.0));
        assert!(near(pq_to_nits(0.7518), 1000.0, 3.0));
        // avanti e indietro
        for nits in [0.5, 10.0, 203.0, 1000.0, 4000.0] {
            assert!(near(pq_to_nits(nits_to_pq(nits)), nits, nits * 1e-3), "{nits} nit");
        }
    }

    #[test]
    fn il_bianco_hlg_va_a_203_nit() {
        // il bianco della BT.2408: 75% del segnale, 203 nit su 1000
        let [r, g, b] = hlg_to_nits([0.75; 3]);
        assert!(near(r, 203.0, 1.5) && r == g && g == b, "{r}");
        let top = hlg_to_nits([1.0; 3])[0];
        assert!(near(top, 1000.0, 1.0), "{top}");
    }

    #[test]
    fn la_curva_della_bt2390() {
        let peak = 1000.0;
        // sotto il ginocchio non cambia niente; il massimo va al bianco
        for nits in [1.0, 20.0, 60.0] {
            assert!(near(eetf(nits, peak), nits, nits * 1e-3), "{nits} nit");
        }
        assert!(near(eetf(peak, peak), WHITE, 1.0));
        assert!(eetf(5000.0, peak) <= WHITE + 1.0, "oltre il massimo dichiarato: il bianco");
        // sale sempre
        let mut last = 0.0;
        for i in 1..=200 {
            let out = eetf(i as f32 * 5.0, peak);
            assert!(out >= last, "a {} nit", i * 5);
            last = out;
        }
        // un video che non supera il bianco resta com'e'
        assert!(near(eetf(150.0, WHITE), 150.0, 0.2));
    }

    #[test]
    fn verso_lo_schermo() {
        let pq = Light::new(Transfer::Pq, true, Some(1000.0));
        // il bianco HDR (203 nit) in un video da 1000 si comprime un po'
        // (sta sopra il ginocchio), ma resta chiaro, e grigio
        let white = nits_to_pq(WHITE);
        let out = to_display([white; 3], pq, 1000.0);
        assert!(out[0] > 0.85 && near(out[0], out[1], 1e-5) && near(out[1], out[2], 1e-5), "{out:?}");
        // il grigio e i colori stanno nella scala; il nero e' nero
        assert_eq!(to_display([0.0; 3], pq, 1000.0), [0.0; 3]);
        let red = to_display([nits_to_pq(400.0), 0.0, 0.0], pq, 1000.0);
        assert!(red[0] > 0.9 && red[1] == 0.0 && red[2] == 0.0, "{red:?}");
        // il verde della BT.2020 e' fuori dalla BT.709: resta verde
        let green = to_display([0.0, nits_to_pq(100.0), 0.0], pq, 1000.0);
        assert!(green[1] > green[0] && green[1] > green[2], "{green:?}");
        // HLG: il bianco al 75% esce bianco
        let hlg = Light::new(Transfer::Hlg, true, None);
        let out = to_display([0.75; 3], hlg, PEAK);
        assert!(out[0] > 0.85, "{out:?}");
        // il video normale non cambia
        assert_eq!(to_display([0.25, 0.5, 1.2], Light::SDR, PEAK), [0.25, 0.5, 1.0]);
        // normale con i primari larghi: il grigio resta lo stesso grigio
        let wide = Light::new(Transfer::Sdr, true, None);
        let gray = to_display([0.5; 3], wide, PEAK);
        assert!(gray.iter().all(|v| near(*v, 0.5, 2e-3)), "{gray:?}");
    }

    #[test]
    fn i_numeri_per_la_scheda() {
        assert!(Light::new(Transfer::Sdr, false, None).plain());
        assert_eq!(Light::new(Transfer::Hlg, true, Some(0.0)).peak, None, "zero: non lo dice");
        assert_eq!(Light::new(Transfer::Pq, true, Some(4000.0)).params(4000.0), [1.0, 4000.0, 1.0, 0.0]);
        // una luce massima assurda resta nei limiti
        assert_eq!(Light::new(Transfer::Pq, false, None).params(50.0)[1], WHITE);
    }
}
