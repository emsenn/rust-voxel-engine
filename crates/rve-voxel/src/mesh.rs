//! Turns blocks into triangles.
//!
//! The mesher is *greedy*: coplanar faces of the same block are merged into
//! as few rectangles as possible. It also bakes ambient occlusion, the
//! darkening of creases and corners, into each vertex.
//!
//! # Vertex layout
//!
//! A mesh is a list of quads, four vertices each, eight bytes per vertex:
//!
//! | byte | content |
//! |---|---|
//! | 0–2 | position within the chunk, `0..=CHUNK_SIZE` on each axis |
//! | 3 | bits 0–2: face normal ([`NORMALS`] index); bits 3–4: ambient occlusion, 0 (dark) to 3 (open); bit 5: glow |
//! | 4–6 | colour, RGB |
//! | 7 | 255 |
//!
//! Every quad is two triangles over its vertices `0 1 2` and `0 2 3`,
//! counter-clockwise seen from outside, so one index buffer serves all
//! meshes.

use rve_protocol::{BlockDef, BlockId};

use crate::{CHUNK_SIZE, PADDED_SIZE, PaddedChunk};

pub const VERTEX_SIZE: usize = 8;
pub const QUAD_SIZE: usize = 4 * VERTEX_SIZE;

/// Face normals, indexed by the value in the low bits of vertex byte 3.
pub const NORMALS: [[i32; 3]; 6] = [[1, 0, 0], [-1, 0, 0], [0, 1, 0], [0, -1, 0], [0, 0, 1], [0, 0, -1]];

const UP: usize = 2;

/// What the mesher needs to know about each block type.
#[derive(Clone, Default)]
pub struct MeshPalette {
    entries: Vec<Entry>,
}

#[derive(Clone, Copy)]
struct Entry {
    side: [u8; 3],
    top: [u8; 3],
    glow: bool,
}

impl MeshPalette {
    pub fn new(defs: &[BlockDef]) -> Self {
        let entries =
            defs.iter().map(|d| Entry { side: d.color, top: d.top_color.unwrap_or(d.color), glow: d.glow }).collect();
        Self { entries }
    }

    fn entry(&self, id: BlockId) -> Entry {
        // An id the palette has not heard of is drawn in a colour that is
        // hard to miss.
        const UNKNOWN: Entry = Entry { side: [255, 0, 255], top: [255, 0, 255], glow: true };
        self.entries.get(id.0 as usize).copied().unwrap_or(UNKNOWN)
    }
}

/// Builds the mesh of the chunk in the middle of `chunk`.
///
/// Most blocks of a chunk show no face: they are air, or buried. The work
/// is arranged so that those cost one bit each and only the faces that end
/// up on screen cost more:
///
/// 1. Reduce the blocks to an occupancy map, one bit per block.
/// 2. Per direction, find the visible faces with a few bit operations per
///    row: a block that is there, next to one that is not.
/// 3. Look at the blocks themselves only for those faces, for their type
///    and the occlusion at their corners.
/// 4. Merge equal faces of a layer into rectangles.
pub fn mesh(chunk: &PaddedChunk, palette: &MeshPalette) -> Vec<u8> {
    const N: usize = CHUNK_SIZE as usize;
    const P: usize = PADDED_SIZE;
    /// The bits of a padded row that lie in the chunk itself.
    const INNER: u64 = ((1 << N) - 1) << 1;

    // Which blocks occlude: one word per row along x, bit `x + 1`, rows
    // indexed by `(z + 1) + (y + 1) * P` like the blocks themselves.
    let mut solid = [0u64; P * P];
    for (bits, row) in solid.iter_mut().zip(chunk.rows()) {
        for (x, id) in row.chunks_exact(2).enumerate() {
            *bits |= u64::from(id[0] | id[1] != 0) << x;
        }
    }
    let row_of = |y: usize, z: usize| (z + 1) + (y + 1) * P;

    let mut out = Vec::new();
    // One layer of faces at a time; 0 means "no face here".
    let mut mask = [0u32; N * N];
    // The faces of one direction: for each layer and each row of it, a bit
    // per face.
    let mut faces = [[0u32; N]; N];

    for (normal, direction) in NORMALS.iter().enumerate() {
        let d = normal / 2;
        let (u, v) = ((d + 1) % 3, (d + 2) % 3);
        let sign = direction[d];

        // A step along each axis, as a change of row and of bit.
        let step = |axis: usize| -> (isize, i32) {
            match axis {
                0 => (0, 1),
                1 => (P as isize, 0),
                _ => (1, 0),
            }
        };
        let ahead = (step(d).0 * sign as isize, step(d).1 * sign);
        let (du, dv) = (step(u), step(v));

        // A face is visible where a block occludes and the one ahead of
        // it does not.
        let mut any = false;
        for y in 0..N {
            for z in 0..N {
                let row = row_of(y, z);
                let here = solid[row];
                let beyond = match (d, sign > 0) {
                    (0, true) => here >> 1,
                    (0, false) => here << 1,
                    _ => solid[(row as isize + ahead.0) as usize],
                };
                let mut visible = ((here & !beyond & INNER) >> 1) as u32;
                while visible != 0 {
                    let x = visible.trailing_zeros() as usize;
                    visible &= visible - 1;
                    let p = [x, y, z];
                    faces[p[d]][p[v]] |= 1 << p[u];
                    any = true;
                }
            }
        }
        if !any {
            continue;
        }

        for (layer, rows) in faces.iter_mut().enumerate() {
            if rows.iter().all(|row| *row == 0) {
                continue;
            }
            for (b, row) in rows.iter().enumerate() {
                let mut bits = *row;
                while bits != 0 {
                    let a = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let mut p = [0usize; 3];
                    p[d] = layer;
                    p[u] = a;
                    p[v] = b;
                    let row = row_of(p[1], p[2]);
                    let block = chunk.at(row * P + p[0] + 1);
                    // The cell the face looks into, and whether the cell
                    // `i` steps along u and `j` along v from it occludes.
                    let (ahead_row, ahead_bit) = (row as isize + ahead.0, p[0] as i32 + 1 + ahead.1);
                    let near = |i: isize, j: isize| {
                        let row = (ahead_row + i * du.0 + j * dv.0) as usize;
                        let bit = ahead_bit + i as i32 * du.1 + j as i32 * dv.1;
                        solid[row] >> bit & 1 != 0
                    };
                    let sides = [near(-1, 0), near(1, 0), near(0, -1), near(0, 1)];
                    let corners = [near(-1, -1), near(1, -1), near(1, 1), near(-1, 1)];
                    let mut key = u32::from(block.0) | 1 << 31;
                    // Corner by corner, counter-clockwise from the one
                    // lowest on both axes.
                    for (corner, (side_u, side_v)) in [(0, 2), (1, 2), (1, 3), (0, 3)].into_iter().enumerate() {
                        key |= occlusion(sides[side_u], sides[side_v], corners[corner]) << (16 + 2 * corner);
                    }
                    mask[a + b * N] = key;
                }
            }

            for b in 0..N {
                // A row without faces has nothing to start a quad from.
                if rows[b] == 0 {
                    continue;
                }
                let mut a = 0;
                while a < N {
                    let key = mask[a + b * N];
                    if key == 0 {
                        a += 1;
                        continue;
                    }
                    let ao = [key >> 16 & 3, key >> 18 & 3, key >> 20 & 3, key >> 22 & 3];
                    let (mut w, mut h) = (1, 1);
                    // Occlusion is interpolated across a quad, so faces may
                    // only be merged where it is constant.
                    if ao[0] == ao[1] && ao[1] == ao[2] && ao[2] == ao[3] {
                        while a + w < N && mask[a + w + b * N] == key {
                            w += 1;
                        }
                        while b + h < N && (0..w).all(|k| mask[a + k + (b + h) * N] == key) {
                            h += 1;
                        }
                    }
                    for row in 0..h {
                        mask[a + (b + row) * N..][..w].fill(0);
                    }

                    let entry = palette.entry(BlockId(key as u16));
                    let color = if normal == UP { entry.top } else { entry.side };
                    let mut corners = [(0, 0, ao[0]), (w, 0, ao[1]), (w, h, ao[2]), (0, h, ao[3])];
                    if sign < 0 {
                        corners.swap(1, 3);
                    }
                    // Put the shared edge of the two triangles between the
                    // darker pair of corners so the shading is symmetric.
                    if corners[0].2 + corners[2].2 > corners[1].2 + corners[3].2 {
                        corners.rotate_left(1);
                    }
                    for (cu, cv, ao) in corners {
                        let mut p = [0u8; 3];
                        p[d] = (layer as i32 + i32::from(sign > 0)) as u8;
                        p[u] = (a + cu) as u8;
                        p[v] = (b + cv) as u8;
                        let flags = normal as u8 | (ao as u8) << 3 | u8::from(entry.glow) << 5;
                        out.extend_from_slice(&[p[0], p[1], p[2], flags, color[0], color[1], color[2], 255]);
                    }
                    a += w;
                }
            }
            // Every face has gone into a quad: the mask is clear again,
            // and so must the layer be for the next direction.
            *rows = [0; N];
        }
    }
    out
}

/// How open a vertex is, from the three blocks around it on the face's side:
/// 3 when none is present, 0 when it sits in a full corner.
fn occlusion(side1: bool, side2: bool, corner: bool) -> u32 {
    if side1 && side2 { 0 } else { 3 - (u32::from(side1) + u32::from(side2) + u32::from(corner)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockRegistry;

    const STONE: BlockId = BlockId(1);

    fn palette() -> MeshPalette {
        MeshPalette::new(BlockRegistry::new().defs())
    }

    struct Vertex {
        pos: [i32; 3],
        normal: usize,
        ao: u8,
    }

    fn quads(mesh: &[u8]) -> Vec<[Vertex; 4]> {
        assert_eq!(mesh.len() % QUAD_SIZE, 0);
        mesh.chunks(QUAD_SIZE)
            .map(|q| {
                [0, 1, 2, 3].map(|i| {
                    let v = &q[i * VERTEX_SIZE..];
                    Vertex {
                        pos: [v[0].into(), v[1].into(), v[2].into()],
                        normal: (v[3] & 7).into(),
                        ao: v[3] >> 3 & 3,
                    }
                })
            })
            .collect()
    }

    /// Every quad must be a rectangle wound counter-clockwise around its normal.
    fn assert_winding(mesh: &[u8]) {
        for quad in quads(mesh) {
            let sub = |a: &Vertex, b: &Vertex| [0, 1, 2].map(|i| a.pos[i] - b.pos[i]);
            for (i, j, k) in [(0, 1, 2), (0, 2, 3)] {
                let (e1, e2) = (sub(&quad[j], &quad[i]), sub(&quad[k], &quad[i]));
                let cross =
                    [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                let n = NORMALS[quad[0].normal];
                let dot = cross[0] * n[0] + cross[1] * n[1] + cross[2] * n[2];
                assert!(dot > 0, "triangle faces away from its normal");
                assert_eq!(cross.iter().filter(|c| **c != 0).count(), 1, "triangle is not axis-aligned");
            }
        }
    }

    #[test]
    fn an_empty_or_buried_chunk_has_no_faces() {
        assert!(mesh(&PaddedChunk::filled(BlockId::AIR), &palette()).is_empty());
        assert!(mesh(&PaddedChunk::filled(STONE), &palette()).is_empty());
    }

    #[test]
    fn a_single_block_is_six_quads() {
        let mut chunk = PaddedChunk::filled(BlockId::AIR);
        chunk.set(3, 4, 5, STONE);
        let m = mesh(&chunk, &palette());
        assert_eq!(m.len(), 6 * QUAD_SIZE);
        assert_winding(&m);
        assert!(quads(&m).iter().flatten().all(|v| v.ao == 3));
    }

    #[test]
    fn coplanar_faces_merge() {
        let mut chunk = PaddedChunk::filled(BlockId::AIR);
        for z in 0..CHUNK_SIZE {
            for x in 0..CHUNK_SIZE {
                chunk.set(x, 0, z, STONE);
            }
        }
        let m = mesh(&chunk, &palette());
        assert_eq!(m.len(), 6 * QUAD_SIZE, "a slab is one quad per side");
        assert_winding(&m);
        let top = quads(&m).into_iter().find(|q| q[0].normal == UP).unwrap();
        let xs: Vec<i32> = top.iter().map(|v| v.pos[0]).collect();
        assert_eq!((xs.iter().min(), xs.iter().max()), (Some(&0), Some(&CHUNK_SIZE)));
        assert!(top.iter().all(|v| v.pos[1] == 1));
    }

    #[test]
    fn faces_against_neighbouring_chunks_are_culled() {
        let mut chunk = PaddedChunk::filled(BlockId::AIR);
        chunk.set(0, 0, 0, STONE);
        chunk.set(-1, 0, 0, STONE); // lives in the neighbouring chunk
        let m = mesh(&chunk, &palette());
        assert_eq!(m.len(), 5 * QUAD_SIZE);
        assert!(quads(&m).iter().all(|q| NORMALS[q[0].normal] != [-1, 0, 0]));
    }

    #[test]
    fn a_block_on_a_floor_darkens_the_floor_around_it() {
        let mut chunk = PaddedChunk::filled(BlockId::AIR);
        for z in 0..CHUNK_SIZE {
            for x in 0..CHUNK_SIZE {
                chunk.set(x, 0, z, STONE);
            }
        }
        chunk.set(10, 1, 10, STONE);
        let m = mesh(&chunk, &palette());
        assert_winding(&m);
        let floor: Vec<_> = quads(&m).into_iter().filter(|q| q[0].normal == UP && q[0].pos[1] == 1).collect();
        assert!(floor.len() > 1, "occluded faces must not merge with open ones");
        let dark = floor.iter().flatten().filter(|v| v.ao < 3).count();
        assert!(dark > 0);
        // The floor's corner touching the block's corner sees one occluder.
        assert!(floor.iter().flatten().any(|v| v.pos == [10, 1, 10] && v.ao == 2));
        // Top of the lone block is fully open.
        let top = quads(&m).into_iter().find(|q| q[0].pos[1] == 2).unwrap();
        assert!(top.iter().all(|v| v.ao == 3));
    }
}
