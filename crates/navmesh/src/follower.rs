//! Path follower: advance an agent along a waypoint list at a speed.

use crate::types::Vec2;
use serde::{Deserialize, Serialize};

/// An agent walking a waypoint list (produced by [`NavMesh::find_path`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathFollower {
    /// Current position.
    pub position: Vec2,
    /// Waypoints still to visit, in order (goal is the last one).
    pub waypoints: Vec<Vec2>,
    /// Movement speed in metres per second.
    pub speed: f32,
    /// Index of the waypoint currently being walked to.
    pub current: usize,
}

impl PathFollower {
    pub fn new(start: Vec2, waypoints: Vec<Vec2>, speed: f32) -> Self {
        Self {
            position: start,
            waypoints,
            speed: speed.max(0.0),
            current: 0,
        }
    }

    /// True once every waypoint has been reached.
    pub fn reached_goal(&self) -> bool {
        self.current >= self.waypoints.len()
    }

    /// Distance still to travel along the remaining waypoints.
    pub fn remaining_distance(&self) -> f32 {
        if self.reached_goal() {
            return 0.0;
        }
        let mut d = self.position.distance(self.waypoints[self.current]);
        for leg in self.waypoints[self.current..].windows(2) {
            d += leg[0].distance(leg[1]);
        }
        d
    }

    /// Advance by `dt` seconds. Moves toward the current waypoint,
    /// consuming as many waypoints as the travelled distance covers
    /// (so a large `dt` never overshoots the goal — the agent stops
    /// exactly on the final waypoint). Returns `true` when the goal
    /// has just been reached (or was already reached).
    pub fn advance(&mut self, dt: f32) -> bool {
        if self.reached_goal() || self.speed <= 0.0 || dt <= 0.0 {
            return self.reached_goal();
        }
        let mut budget = self.speed * dt;
        while budget > 0.0 && !self.reached_goal() {
            let target = self.waypoints[self.current];
            let dist = self.position.distance(target);
            if dist <= budget {
                self.position = target;
                budget -= dist;
                self.current += 1;
            } else {
                let t = budget / dist;
                self.position = Vec2::new(
                    self.position.x + (target.x - self.position.x) * t,
                    self.position.z + (target.z - self.position.z) * t,
                );
                budget = 0.0;
            }
        }
        self.reached_goal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;
    use crate::NavmeshBuilder;

    #[test]
    fn follower_reaches_goal_at_speed() {
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 10.0, 10.0))
            .obstacle(Rect::new(3.0, 4.0, 10.0, 6.0))
            .build()
            .unwrap();
        let path = mesh
            .find_path(Vec2::new(5.0, 1.0), Vec2::new(5.0, 9.0))
            .unwrap();
        let mut follower = PathFollower::new(Vec2::new(5.0, 1.0), path.clone(), 2.0);
        let mut steps = 0;
        while !follower.advance(0.1) {
            steps += 1;
            assert!(steps < 10_000, "follower never arrived");
        }
        let goal = *path.last().unwrap();
        assert_eq!(follower.position, goal);
        assert!(follower.reached_goal());
        assert_eq!(follower.remaining_distance(), 0.0);
    }

    #[test]
    fn follower_never_overshoots_on_a_large_dt() {
        let mut f = PathFollower::new(
            Vec2::new(0.0, 0.0),
            vec![Vec2::new(1.0, 0.0)],
            5.0,
        );
        assert!(f.advance(100.0));
        assert_eq!(f.position, Vec2::new(1.0, 0.0));
    }

    #[test]
    fn follower_with_empty_path_is_already_there() {
        let mut f = PathFollower::new(Vec2::new(0.0, 0.0), vec![], 1.0);
        assert!(f.reached_goal());
        assert!(f.advance(1.0));
    }

    #[test]
    fn follower_remaining_distance_sums_legs() {
        let f = PathFollower::new(
            Vec2::new(0.0, 0.0),
            vec![Vec2::new(3.0, 0.0), Vec2::new(3.0, 4.0)],
            1.0,
        );
        assert!((f.remaining_distance() - 7.0).abs() < 1e-6);
    }
}
