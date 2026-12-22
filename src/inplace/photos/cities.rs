//! The town a photo was taken in: the nearest of the places with more than
//! 1,000 inhabitants, as Nextcloud names it.
//!
//! The table is built in, so nothing about a photo's position leaves the
//! server and nothing has to be downloaded. `inplace/tools/cities.py` makes
//! it from GeoNames' `cities1000` (CC BY 4.0, <https://www.geonames.org>).
//!
//! It is unpacked at first use, about 5 MB, and searched as a k-d tree over
//! points on the unit sphere, so the poles and the date line are no
//! exception.

use std::io::Read;
use std::sync::LazyLock;

static TABLE: &[u8] = include_bytes!("cities.gz");
static CITIES: LazyLock<Cities> =
    LazyLock::new(|| Cities::unpack(TABLE).expect("the built-in city table is intact"));

type Point = [f32; 3];

struct Cities {
    /// A balanced tree in place: the middle of a range splits it by the
    /// axis of its depth.
    tree: Vec<(Point, u32)>,
    names: String,
    /// Where each name starts, and the end of the last.
    starts: Vec<u32>,
}

/// The name of the town nearest to a position in degrees. None for a
/// position that is none.
pub fn nearest(latitude: f64, longitude: f64) -> Option<&'static str> {
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return None;
    }
    CITIES.nearest(point(latitude, longitude))
}

fn point(latitude: f64, longitude: f64) -> Point {
    let (lat, lon) = (latitude.to_radians(), longitude.to_radians());
    [
        (lat.cos() * lon.cos()) as f32,
        (lat.cos() * lon.sin()) as f32,
        lat.sin() as f32,
    ]
}

fn distance(a: &Point, b: &Point) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

impl Cities {
    fn unpack(packed: &[u8]) -> Option<Self> {
        let mut raw = Vec::new();
        flate2::read::GzDecoder::new(packed)
            .read_to_end(&mut raw)
            .ok()?;
        let (n, rest) = raw.split_first_chunk::<4>()?;
        let n = u32::from_le_bytes(*n) as usize;
        let (degrees, names) = rest.split_at_checked(n.checked_mul(8)?)?;
        let degree = |i: usize| {
            let (chunks, _) = degrees.as_chunks::<4>();
            f64::from(i32::from_le_bytes(chunks[i])) / 1e5
        };
        let mut tree: Vec<(Point, u32)> = (0..n)
            .map(|i| (point(degree(i), degree(n + i)), i as u32))
            .collect();
        balance(&mut tree, 0);
        let mut text = String::with_capacity(names.len());
        let mut starts = Vec::with_capacity(n + 1);
        for name in std::str::from_utf8(names).ok()?.split('\n') {
            starts.push(text.len() as u32);
            text.push_str(name);
        }
        starts.push(text.len() as u32);
        (starts.len() == n + 1).then_some(Self {
            tree,
            names: text,
            starts,
        })
    }

    fn nearest(&self, at: Point) -> Option<&str> {
        let mut best = (f32::INFINITY, 0);
        search(&self.tree, 0, &at, &mut best);
        let i = best.1 as usize;
        best.0
            .is_finite()
            .then(|| &self.names[self.starts[i] as usize..self.starts[i + 1] as usize])
    }
}

fn balance(points: &mut [(Point, u32)], axis: usize) {
    if points.len() < 2 {
        return;
    }
    let mid = points.len() / 2;
    points.select_nth_unstable_by(mid, |a, b| a.0[axis].total_cmp(&b.0[axis]));
    let (left, right) = points.split_at_mut(mid);
    balance(left, (axis + 1) % 3);
    balance(&mut right[1..], (axis + 1) % 3);
}

fn search(points: &[(Point, u32)], axis: usize, at: &Point, best: &mut (f32, u32)) {
    let mid = points.len() / 2;
    let Some((city, i)) = points.get(mid) else {
        return;
    };
    let d = distance(city, at);
    if d < best.0 {
        *best = (d, *i);
    }
    let side = at[axis] - city[axis];
    let (left, right) = (&points[..mid], &points[mid + 1..]);
    let (near, far) = if side < 0.0 {
        (left, right)
    } else {
        (right, left)
    };
    search(near, (axis + 1) % 3, at, best);
    if side * side < best.0 {
        search(far, (axis + 1) % 3, at, best);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names the reference gave photos taken there.
    #[test]
    fn a_position_has_the_name_nextcloud_gives_it() {
        for (lat, lon, name) in [
            (51.9607, 7.6261, "Münster"),
            (48.8566, 2.3522, "Paris 04 Hôtel-de-Ville"),
            (51.8386, 6.6150, "Bocholt"),
            (78.5, 14.0, "Longyearbyen"),
            (0.0, 0.0, "Dixcove"),
            (-16.5, 179.95, "Labasa"),
        ] {
            assert_eq!(nearest(lat, lon), Some(name), "{lat} {lon}");
        }
    }

    /// Nextcloud compares degrees and names Tubou here, twice as far away
    /// on this side of the date line.
    #[test]
    fn the_date_line_is_no_border() {
        assert_eq!(nearest(-16.5, -179.9), Some("Labasa"));
    }

    #[test]
    fn a_position_off_the_globe_has_no_name() {
        for (lat, lon) in [(91.0, 0.0), (0.0, 181.0), (f64::NAN, 0.0)] {
            assert_eq!(nearest(lat, lon), None);
        }
    }

    #[test]
    fn the_tree_finds_what_a_full_scan_finds() {
        for i in 0..200_u32 {
            let lat = f64::from(i * 7919 % 1800) / 10.0 - 90.0;
            let lon = f64::from(i * 104_729 % 3600) / 10.0 - 180.0;
            let at = point(lat, lon);
            let scan = CITIES.tree.iter().map(|c| distance(&c.0, &at));
            let scan = scan.fold(f32::INFINITY, f32::min);
            let mut best = (f32::INFINITY, 0);
            search(&CITIES.tree, 0, &at, &mut best);
            assert_eq!(best.0, scan, "{lat} {lon}");
        }
    }
}
