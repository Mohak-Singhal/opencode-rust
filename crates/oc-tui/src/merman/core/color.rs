//! Port of upstream `core/color/style.ts`.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DiagramRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl DiagramRgba {
    pub fn from_ints(r: i32, g: i32, b: i32, a: i32) -> Self {
        let c = |v: i32| v.clamp(0, 255) as u8;
        Self {
            r: c(r),
            g: c(g),
            b: c(b),
            a: c(a),
        }
    }
    pub fn from_ints_f(r: f64, g: f64, b: f64, a: f64) -> Self {
        let c = |v: f64| v.round().clamp(0.0, 255.0) as u8;
        Self {
            r: c(r),
            g: c(g),
            b: c(b),
            a: c(a),
        }
    }
    pub fn to_ints(&self) -> (i32, i32, i32, i32) {
        (self.r as i32, self.g as i32, self.b as i32, self.a as i32)
    }
    pub fn equals(&self, o: &Self) -> bool {
        self == o
    }
}

pub type DiagramRgb = [i32; 3];
pub type DiagramFadeStep = i32;
pub const DIAGRAM_FADE_STEPS: [DiagramFadeStep; 5] = [1, 2, 3, 4, 5];
pub fn rgba(rgb: DiagramRgb) -> DiagramRgba {
    DiagramRgba::from_ints(rgb[0], rgb[1], rgb[2], 255)
}

pub fn blend_color(
    from: Option<DiagramRgba>,
    to: Option<DiagramRgba>,
    amount: f64,
) -> Option<DiagramRgba> {
    match (from, to) {
        (None, None) => None,
        (Some(c), None) => Some(c),
        (None, Some(c)) => Some(c),
        (Some(f), Some(t)) => {
            let (fr, fg, fb, fa) = f.to_ints();
            let (tr, tg, tb, ta) = t.to_ints();
            let mix = |l: i32, r: i32| l as f64 + (r - l) as f64 * amount;
            Some(DiagramRgba::from_ints_f(
                mix(fr, tr),
                mix(fg, tg),
                mix(fb, tb),
                mix(fa, ta),
            ))
        }
    }
}
pub fn blend_color_some(from: DiagramRgba, to: DiagramRgba, amount: f64) -> DiagramRgba {
    blend_color(Some(from), Some(to), amount)
        .expect("blend_color returns Some when both inputs are Some")
}
pub fn colors_equal(l: Option<DiagramRgba>, r: Option<DiagramRgba>) -> bool {
    l == r
}
pub fn create_color_ramp_theme(
    from: DiagramRgba,
    to: DiagramRgba,
    count: usize,
) -> Vec<DiagramRgba> {
    (0..count)
        .map(|i| blend_color_some(from, to, (i + 1) as f64 / (count + 1) as f64))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blends_optional() {
        let black = DiagramRgba::from_ints(0, 0, 0, 255);
        let white = DiagramRgba::from_ints(10, 20, 30, 255);
        assert!(rgba([1, 2, 3]).equals(&DiagramRgba::from_ints(1, 2, 3, 255)));
        assert!(
            blend_color_some(black, white, 0.5).equals(&DiagramRgba::from_ints(5, 10, 15, 255))
        );
        assert_eq!(blend_color(None, Some(white), 0.5), Some(white));
        assert_eq!(blend_color(None, None, 0.5), None);
    }
    #[test]
    fn ramps() {
        let t = create_color_ramp_theme(
            DiagramRgba::from_ints(0, 0, 0, 255),
            DiagramRgba::from_ints(12, 24, 36, 255),
            3,
        );
        assert!(t[0].equals(&DiagramRgba::from_ints(3, 6, 9, 255)));
        assert!(t[2].equals(&DiagramRgba::from_ints(9, 18, 27, 255)));
    }
}
