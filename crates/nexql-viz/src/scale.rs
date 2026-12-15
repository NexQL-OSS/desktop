//! Axis maths and number formatting.

/// Evenly spaced tick values and the domain they cover.
#[derive(Debug, Clone, PartialEq)]
pub struct Ticks {
    pub values: Vec<f64>,
    pub lo: f64,
    pub hi: f64,
}

fn nice_step(raw: f64) -> f64 {
    if raw <= 0.0 || !raw.is_finite() {
        return 1.0;
    }
    let exp = raw.log10().floor();
    let base = 10f64.powf(exp);
    let frac = raw / base;
    let nice = if frac <= 1.0 {
        1.0
    } else if frac <= 2.0 {
        2.0
    } else if frac <= 2.5 {
        2.5
    } else if frac <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * base
}

/// Round ticks around `min..max`, about `target` of them.
pub fn nice_ticks(min: f64, max: f64, target: usize) -> Ticks {
    let (mut min, mut max) = (min, max);
    if !min.is_finite() || !max.is_finite() {
        (min, max) = (0.0, 1.0);
    }
    if (max - min).abs() < f64::EPSILON {
        if max == 0.0 {
            max = 1.0;
        } else {
            let pad = max.abs() * 0.1;
            min -= pad;
            max += pad;
        }
    }
    let step = nice_step((max - min) / target.max(2) as f64);
    let lo = (min / step).floor() * step;
    let hi = (max / step).ceil() * step;
    let mut values = Vec::new();
    let mut v = lo;
    let mut guard = 0;
    while v <= hi + step * 1e-9 && guard < 64 {
        // Avoid -0 and float dust such as 0.30000000000000004.
        values.push((v / step).round() * step);
        v += step;
        guard += 1;
    }
    Ticks { values, lo, hi }
}

/// A number for text: thousands separators, at most two decimals, no
/// trailing zeros.
pub fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "–".into();
    }
    let rounded = (v * 100.0).round() / 100.0;
    let negative = rounded < 0.0;
    let abs = rounded.abs();
    let mut text = format!("{abs:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    let (int, frac) = match text.split_once('.') {
        Some((i, f)) => (i.to_string(), Some(f.to_string())),
        None => (text, None),
    };
    let mut grouped = String::new();
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let mut out = String::new();
    if negative && (grouped != "0" || frac.is_some()) {
        out.push('-');
    }
    out.push_str(&grouped);
    if let Some(f) = frac {
        out.push('.');
        out.push_str(&f);
    }
    out
}

/// A short axis label: 5000 is `5k`, 2_500_000 is `2.5M`.
pub fn fmt_axis(v: f64) -> String {
    let abs = v.abs();
    let (scaled, suffix) = if abs >= 1e9 {
        (v / 1e9, "B")
    } else if abs >= 1e6 {
        (v / 1e6, "M")
    } else if abs >= 1e3 {
        (v / 1e3, "k")
    } else {
        (v, "")
    };
    let mut text = format!("{scaled:.2}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    if text == "-0" {
        text = "0".into();
    }
    format!("{text}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_round() {
        let t = nice_ticks(0.0, 4400.0, 5);
        assert_eq!(t.values, vec![0.0, 1000.0, 2000.0, 3000.0, 4000.0, 5000.0]);
        assert_eq!(t.hi, 5000.0);
        let t = nice_ticks(0.0, 9.0, 4);
        assert_eq!(t.hi, 10.0);
        let t = nice_ticks(5.0, 5.0, 4);
        assert!(t.lo < 5.0 && t.hi > 5.0);
        let t = nice_ticks(0.0, 0.0, 4);
        assert_eq!(t.hi, 1.0);
    }

    #[test]
    fn numbers_read_well() {
        assert_eq!(fmt_num(4118402.0), "4,118,402");
        assert_eq!(fmt_num(7.9), "7.9");
        assert_eq!(fmt_num(0.4), "0.4");
        assert_eq!(fmt_num(-1234.5), "-1,234.5");
        assert_eq!(fmt_num(36.0), "36");
        assert_eq!(fmt_axis(5000.0), "5k");
        assert_eq!(fmt_axis(2500.0), "2.5k");
        assert_eq!(fmt_axis(250.0), "250");
        assert_eq!(fmt_axis(1_500_000.0), "1.5M");
        assert_eq!(fmt_axis(0.0), "0");
    }
}
