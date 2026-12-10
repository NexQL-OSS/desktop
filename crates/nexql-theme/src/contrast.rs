/// Converts a packed `0xRRGGBBAA` color to relative sRGB luminance (WCAG 2.1).
pub fn relative_luminance(rgba: u32) -> f64 {
    let channel = |shift: u32| -> f64 {
        let c = ((rgba >> shift) & 0xFF) as f64 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(24) + 0.7152 * channel(16) + 0.0722 * channel(8)
}

/// Computes the WCAG 2.1 contrast ratio (`1.0 ..= 21.0`) between two packed `0xRRGGBBAA` colors.
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let l1 = relative_luminance(a);
    let l2 = relative_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}
