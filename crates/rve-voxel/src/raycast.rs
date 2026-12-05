use rve_protocol::{BlockPos, Vec3};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RayHit {
    /// The block that stopped the ray.
    pub pos: BlockPos,
    /// The empty block the ray was in just before, i.e. where a block placed
    /// against the hit face goes. Equal to `pos` if the ray started inside.
    pub previous: BlockPos,
    pub distance: f32,
}

/// Walks the grid along a ray and returns the first block for which `stops`
/// is true, visiting every block the ray passes through exactly once.
///
/// `dir` does not need to be normalised; `max_distance` is in blocks.
pub fn raycast(
    origin: Vec3,
    dir: Vec3,
    max_distance: f32,
    mut stops: impl FnMut(BlockPos) -> bool,
) -> Option<RayHit> {
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if len == 0.0 || !len.is_finite() {
        return None;
    }
    let dir = [dir[0] / len, dir[1] / len, dir[2] / len];
    let start = BlockPos::containing(origin);
    let mut cell = [start.x, start.y, start.z];
    let mut step = [0i32; 3];
    // Distance along the ray to the next grid plane on each axis, and
    // between consecutive planes.
    let mut t_next = [f32::INFINITY; 3];
    let mut t_delta = [f32::INFINITY; 3];
    for a in 0..3 {
        if dir[a] > 0.0 {
            step[a] = 1;
            t_delta[a] = 1.0 / dir[a];
            t_next[a] = (cell[a] as f32 + 1.0 - origin[a]) * t_delta[a];
        } else if dir[a] < 0.0 {
            step[a] = -1;
            t_delta[a] = -1.0 / dir[a];
            t_next[a] = (origin[a] - cell[a] as f32) * t_delta[a];
        }
    }
    let mut previous = cell;
    let mut distance = 0.0;
    loop {
        let pos = BlockPos::new(cell[0], cell[1], cell[2]);
        if stops(pos) {
            let previous = BlockPos::new(previous[0], previous[1], previous[2]);
            return Some(RayHit { pos, previous, distance });
        }
        let axis = if t_next[0] <= t_next[1] && t_next[0] <= t_next[2] {
            0
        } else if t_next[1] <= t_next[2] {
            1
        } else {
            2
        };
        distance = t_next[axis];
        if distance > max_distance {
            return None;
        }
        previous = cell;
        cell[axis] += step[axis];
        t_next[axis] += t_delta[axis];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hits_the_first_block_and_reports_the_face() {
        let wall = |p: BlockPos| p.x == 5;
        let hit = raycast([0.5, 0.5, 0.5], [1.0, 0.0, 0.0], 10.0, wall).unwrap();
        assert_eq!(hit.pos, BlockPos::new(5, 0, 0));
        assert_eq!(hit.previous, BlockPos::new(4, 0, 0));
        assert!((hit.distance - 4.5).abs() < 1e-5);
        assert!(raycast([0.5, 0.5, 0.5], [1.0, 0.0, 0.0], 4.0, wall).is_none());
        assert!(raycast([0.5, 0.5, 0.5], [-1.0, 0.0, 0.0], 50.0, wall).is_none());
    }

    #[test]
    fn works_in_negative_space_and_diagonally() {
        let floor = |p: BlockPos| p.y < -3;
        let hit = raycast([-0.5, 0.5, -0.5], [-1.0, -1.0, -0.2], 20.0, floor).unwrap();
        assert_eq!(hit.pos.y, -4);
        assert_eq!(hit.previous.y, -3);
        assert_eq!(hit.pos.x, hit.previous.x);
    }

    #[test]
    fn a_ray_starting_inside_a_block_hits_it() {
        let hit = raycast([0.5, 0.5, 0.5], [0.0, 1.0, 0.0], 5.0, |_| true).unwrap();
        assert_eq!(hit.pos, hit.previous);
        assert_eq!(hit.distance, 0.0);
    }
}
