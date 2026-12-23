//! Which size Nextcloud answers a preview in.
//!
//! Measured on the 35.0.4 reference: a request for `x` by `y` is a wish. The
//! picture is never enlarged, never larger than [`MAX`] on a side, and
//! rounded up to one of a few sizes (64, 256, 1024, 4096 on one side), so
//! that clients with slightly different screens share a file.

/// The longest side of a preview.
pub const MAX: u32 = 4096;

/// The query of a preview request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    pub x: i64,
    pub y: i64,
    /// `a`: the whole picture inside the box, instead of a cut from its
    /// middle that fills it.
    pub whole: bool,
    /// `mode=cover`: with `a`, as small as fills the box.
    pub cover: bool,
}

impl Wanted {
    /// The picture as large as previews get.
    pub const LARGEST: Self = Self {
        x: -1,
        y: -1,
        whole: true,
        cover: false,
    };

    pub fn cut(x: i64, y: i64) -> Self {
        Self {
            x,
            y,
            whole: false,
            cover: false,
        }
    }

    /// Whether Nextcloud takes these numbers at all.
    pub fn is_valid(&self) -> bool {
        (self.x > 0 || self.x == -1) && (self.y > 0 || self.y == -1)
    }

    /// The size of the preview of a `width` by `height` picture.
    pub fn of(&self, width: u32, height: u32) -> (u32, u32) {
        let (width, height) = largest(width, height);
        let (mw, mh) = (f64::from(width), f64::from(height));
        let (mut w, mut h) = match (self.x, self.y) {
            (-1, -1) => return (width, height),
            (-1, y) => (y as f64 * mw / mh, y as f64),
            (x, -1) => (x as f64, x as f64 * mh / mw),
            (x, y) => (x as f64, y as f64),
        };
        if self.whole {
            let (across, down) = (w / mw, h / mh);
            let scale = if self.cover {
                across.max(down)
            } else {
                across.min(down)
            };
            (w, h) = (mw * scale, mh * scale);
        }
        if w != mw && h != mh {
            let (pw, ph) = (step(w), step(h));
            let by = (w / pw).max(h / ph);
            (w, h) = (w / by, h / by);
        }
        if w > mw {
            (w, h) = (mw, h * mw / w);
        }
        if h > mh {
            (w, h) = (w * mh / h, mh);
        }
        let whole = |v: f64| (v.round() as u32).max(1);
        (whole(w), whole(h))
    }
}

/// A picture of this size, no longer than [`MAX`] on a side.
fn largest(width: u32, height: u32) -> (u32, u32) {
    let long = width.max(height).max(1);
    if long <= MAX {
        return (width.max(1), height.max(1));
    }
    let of = |v: u32| (f64::from(v) * f64::from(MAX) / f64::from(long)).round() as u32;
    (of(width).max(1), of(height).max(1))
}

/// The next of 64, 256, 1024, 4096, …
fn step(v: f64) -> f64 {
    let mut step = 64.0;
    while step < v && step < 1e9 {
        step *= 4.0;
    }
    step
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every line is an answer of the reference.
    #[test]
    fn sizes_are_the_references() {
        const BIG: (u32, u32) = (3000, 2000);
        const TALL: (u32, u32) = (1000, 5000);
        const TINY: (u32, u32) = (20, 10);
        // picture, x, y, a, cover, answer
        for (of, x, y, whole, cover, answer) in [
            (BIG, 32, 32, false, false, (64, 64)),
            (BIG, 32, 32, true, false, (64, 43)),
            (BIG, 65, 65, true, false, (96, 64)),
            (BIG, 300, 300, false, false, (1024, 1024)),
            (BIG, 300, 100, false, false, (768, 256)),
            (BIG, 100, 300, false, false, (256, 768)),
            (BIG, 256, 256, true, true, (384, 256)),
            (BIG, 300, 100, true, false, (256, 171)),
            (BIG, 300, 100, false, true, (768, 256)),
            (BIG, 1024, 1024, true, false, (1024, 683)),
            (BIG, 1025, 1025, true, false, (1536, 1024)),
            (BIG, 1920, 1080, true, false, BIG),
            (BIG, 8000, 8000, true, false, BIG),
            (BIG, -1, -1, false, false, BIG),
            (TALL, 32, 32, true, false, (13, 64)),
            (TALL, 300, 300, false, false, (819, 819)),
            (TALL, 300, 100, true, false, (51, 256)),
            (TALL, 300, 100, true, true, (819, 4096)),
            (TALL, 1920, 1080, true, false, (256, 1280)),
            (TALL, -1, -1, false, false, (819, 4096)),
            (TINY, 32, 32, false, false, (10, 10)),
            (TINY, 32, 32, true, false, TINY),
            (TINY, 300, 100, false, false, (20, 7)),
            (TINY, 100, 300, false, false, (3, 10)),
            ((300, 200), 400, 32, false, false, (300, 24)),
        ] {
            let wanted = Wanted { x, y, whole, cover };
            assert_eq!(wanted.of(of.0, of.1), answer, "{of:?} {wanted:?}");
        }
    }

    #[test]
    fn nothing_is_no_size() {
        assert!(!Wanted::cut(0, 0).is_valid());
        assert!(!Wanted::cut(-5, 3).is_valid());
        assert!(Wanted::cut(-1, 64).is_valid() && Wanted::LARGEST.is_valid());
        // Whatever a file claims, there is a size to answer.
        assert_eq!(Wanted::cut(1, 1).of(0, 0), (1, 1));
        assert_eq!(Wanted::cut(i64::MAX, 1).of(10, 10).0, 10);
    }
}
