//! Finds `.unit` files whose meshes name a geometry or a skin the file doesn't have. The game doesn't
//! check them: it reads past the list and crashes when the unit spawns.
//!
//! The mesh table follows the scene graph: u32 count, then per mesh u32 name, u32 node, u32 geometry,
//! u32 skin (0 for none), u32 flags. Geometry and skin share one list of ids from 1: the geometries
//! first, then the skins. The sections before the scene graph aren't read, so the graph is found by
//! shape. A unit counts as bad only when no place that could hold the table gives ids that exist, and
//! a unit that can't be read counts as unknown.
//!
//! The same file is in Minediver (core/src) and in Obsidian Launcher (core/src): change both.

/// A mesh that names something the unit doesn't have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadMesh {
    /// The place of the mesh in the table, from 0.
    pub mesh: usize,
    pub geometry: u32,
    pub skin: u32,
    pub geometries: u32,
    pub skins: u32,
}

impl std::fmt::Display for BadMesh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (g, s) = (self.geometries, self.skins);
        write!(f, "mesh {} uses geometry id {} and skin id {}, but this model has ", self.mesh, self.geometry, self.skin)?;
        match g {
            0 => write!(f, "no geometries")?,
            1 => write!(f, "geometry id 1")?,
            _ => write!(f, "geometry ids 1 to {g}")?,
        }
        match s {
            0 => write!(f, " and no skins"),
            1 => write!(f, " and skin id {}", g + 1),
            _ => write!(f, " and skin ids {} to {}", g + 1, g + s),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    Good,
    Bad(BadMesh),
    /// Not a unit this can read, or no mesh table was found.
    Unknown,
}

const VERSION: u32 = 144;

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl Cur<'_> {
    fn skip(&mut self, n: usize) -> Option<()> {
        self.p = self.p.checked_add(n).filter(|&p| p <= self.d.len())?;
        Some(())
    }
    /// Skips `n` items of `size` bytes.
    fn skip_all(&mut self, n: u32, size: usize) -> Option<()> {
        self.skip((n as usize).checked_mul(size)?)
    }
    fn u32(&mut self) -> Option<u32> {
        let v = word(self.d, self.p)?;
        self.p += 4;
        Some(v)
    }
}

fn word(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// Geometry count, skin count, nodes the skins need, and where the skins end.
fn head(d: &[u8]) -> Option<(u32, u32, usize, usize)> {
    let mut c = Cur { d, p: 0 };
    if c.u32()? != VERSION {
        return None;
    }
    let geometries = c.u32()?;
    for _ in 0..geometries {
        let vertex_bytes = c.u32()?;
        c.skip_all(vertex_bytes, 1)?;
        c.skip(16)?; // head, vertex count, stride
        let channels = c.u32()?;
        c.skip_all(channels, 17)?;
        c.skip(16)?; // index format, index count
        let index_bytes = c.u32()?;
        c.skip_all(index_bytes, 1)?;
        let batches = c.u32()?;
        c.skip_all(batches, 16)?;
        c.skip(28)?; // bounds
        for _ in 0..c.u32()? {
            let len = c.u32()?;
            c.skip_all(len, 1)?;
        }
    }
    let skins = c.u32()?;
    let mut nodes = 1usize;
    for _ in 0..skins {
        let bones = c.u32()?;
        c.skip_all(bones, 64)?;
        for _ in 0..c.u32()? {
            nodes = nodes.max(c.u32()? as usize + 1);
        }
        for _ in 0..c.u32()? {
            let set = c.u32()?;
            c.skip_all(set, 4)?;
        }
    }
    Some((geometries, skins, nodes, c.p))
}

/// The end of a scene graph that starts at `at`, and the number of nodes, if it has the shape of one.
fn graph(d: &[u8], at: usize, need: usize) -> Option<(usize, usize)> {
    let n = word(d, at)? as usize;
    if n < need || n > 4096 {
        return None;
    }
    let worlds = at + 4 + n * 60;
    let parents = worlds + n * 64;
    let end = parents + n * 8;
    if end > d.len() {
        return None;
    }
    for i in 0..n {
        let w = word(d, parents + i * 4)?;
        if w != 0 && (i == 0 || w & 0xffff != 1 || (w >> 16) as usize >= i) {
            return None;
        }
    }
    for i in 0..n {
        let m = |k: usize| word(d, worlds + i * 64 + k * 4).map(f32::from_bits);
        for k in 0..16 {
            if !m(k)?.is_finite() {
                return None;
            }
        }
        if m(3)?.abs() > 1e-4 || m(7)?.abs() > 1e-4 || m(11)?.abs() > 1e-4 || (m(15)? - 1.0).abs() > 1e-4 {
            return None;
        }
    }
    Some((end, n))
}

/// Checks the geometry and skin of every mesh of a unit.
pub fn check(d: &[u8]) -> Checked {
    let Some((geometries, skins, need, from)) = head(d) else { return Checked::Unknown };
    let ids = geometries as u64 + skins as u64;
    let mut bad = None;
    for at in from..d.len() {
        let Some((end, nodes)) = graph(d, at, need) else { continue };
        let Some(count) = word(d, end).filter(|&c| (1..=4096).contains(&c)) else { continue };
        let mut wrong = None;
        let table = (0..count as usize).all(|i| {
            let p = end + 4 + i * 20;
            let (Some(node), Some(geometry), Some(skin), Some(flags)) = (word(d, p + 4), word(d, p + 8), word(d, p + 12), word(d, p + 16)) else { return false };
            // What a table looks like, ids that don't exist included.
            if node as usize >= nodes || geometry > 0xffff || skin > 0xffff || flags > 0xffff {
                return false;
            }
            let good = (1..=geometries).contains(&geometry) && (skin == 0 || (skin > geometries && skin as u64 <= ids));
            if !good && wrong.is_none() {
                wrong = Some(BadMesh { mesh: i, geometry, skin, geometries, skins });
            }
            true
        });
        match (table, wrong) {
            (true, None) => return Checked::Good,
            (true, Some(_)) if bad.is_none() => bad = wrong,
            _ => {}
        }
    }
    bad.map_or(Checked::Unknown, Checked::Bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(out: &mut Vec<u8>, words: &[u32]) {
        for v in words {
            out.extend(v.to_le_bytes());
        }
    }

    fn identity(out: &mut Vec<u8>) {
        for i in 0..16 {
            out.extend((if i % 5 == 0 { 1f32 } else { 0.0 }).to_le_bytes());
        }
    }

    /// A unit with empty geometries, skins of one bone, a graph of two nodes and these meshes
    /// (node, geometry, skin, flags).
    fn unit(geometries: u32, skins: u32, meshes: &[[u32; 4]]) -> Vec<u8> {
        let mut d = Vec::new();
        w(&mut d, &[144, geometries]);
        for _ in 0..geometries {
            w(&mut d, &[4, 0xAABBCCDD, 0, 0, 1, 4, 1]); // vertex bytes, vertices, head, count, stride, channels
            d.extend([0u8; 17]);
            w(&mut d, &[0, 0, 0, 3, 6]); // index format, index count, index bytes
            d.extend([0u8; 6]);
            w(&mut d, &[1, 0, 0, 1, 0]); // one batch
            d.extend([0u8; 28]); // bounds
            w(&mut d, &[1, 3]);
            d.extend(b"mat");
        }
        w(&mut d, &[skins]);
        for _ in 0..skins {
            w(&mut d, &[1]);
            identity(&mut d);
            w(&mut d, &[1, 1, 1, 1, 0]); // nodes, one bone set
        }
        d.extend([0xEE; 37]); // the sections that aren't read
        w(&mut d, &[2]);
        for _ in 0..2 {
            for f in [1f32, 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 0., 1., 1., 1.] {
                d.extend(f.to_le_bytes());
            }
        }
        identity(&mut d);
        identity(&mut d);
        w(&mut d, &[0, 1, 0x1234_5678, 0x9ABC_DEF0]); // parents, names
        w(&mut d, &[meshes.len() as u32]);
        for m in meshes {
            w(&mut d, &[0x7f84_df59]);
            w(&mut d, m);
        }
        w(&mut d, &[0, 0, 0, 0, 0, 0]);
        d
    }

    #[test]
    fn ids_that_exist_are_good() {
        assert_eq!(check(&unit(2, 1, &[[1, 1, 0, 0], [1, 2, 3, 3]])), Checked::Good);
        assert_eq!(check(&unit(1, 0, &[[0, 1, 0, 3]])), Checked::Good);
    }

    #[test]
    fn a_geometry_taken_out_without_renumbering_is_bad() {
        let bad = BadMesh { mesh: 1, geometry: 2, skin: 3, geometries: 1, skins: 1 };
        assert_eq!(check(&unit(1, 1, &[[1, 1, 0, 0], [1, 2, 3, 3]])), Checked::Bad(bad));
        assert_eq!(bad.to_string(), "mesh 1 uses geometry id 2 and skin id 3, but this model has geometry id 1 and skin id 2");
        assert_eq!(check(&unit(1, 1, &[[1, 1, 0, 0], [1, 1, 2, 3]])), Checked::Good, "renumbered");
    }

    #[test]
    fn a_skin_that_is_a_geometry_or_past_the_end_is_bad() {
        assert!(matches!(check(&unit(2, 1, &[[1, 2, 1, 3]])), Checked::Bad(_)));
        assert!(matches!(check(&unit(2, 1, &[[1, 2, 4, 3]])), Checked::Bad(_)));
    }

    #[test]
    fn what_cannot_be_read_is_unknown() {
        assert_eq!(check(b""), Checked::Unknown);
        assert_eq!(check(b"not a unit at all, just text"), Checked::Unknown);
        let d = unit(2, 1, &[[1, 1, 0, 0], [1, 2, 3, 3]]);
        for n in 0..d.len() {
            assert!(!matches!(check(&d[..n]), Checked::Bad(_)), "cut at {n}");
        }
        let mut other = d.clone();
        other[0] = 145;
        assert_eq!(check(&other), Checked::Unknown, "another version");
        let mut huge = d;
        huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(check(&huge), Checked::Unknown, "a count past the end");
    }
}
