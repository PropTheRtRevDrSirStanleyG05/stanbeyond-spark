//! NPC population — crowds, daily schedules, ambient AI (open-world item 52).
//!
//! Headless model + runtime only; no UI here. The editor presents NPCs,
//! schedules and densities as dropdowns/checkboxes (see README.md).
//!
//! NPCs walk: [`Population::step`] moves each ticked NPC toward its
//! current scheduled location. Schedule location names resolve through
//! the named-location registry ([`Population::register_location`]);
//! the walk follows the navmesh when one is set
//! ([`Population::set_navmesh`], read-only use of the navmesh crate's
//! `find_path` + `PathFollower`) and is a straight line otherwise.
//! While travelling the NPC's activity reads `Wander`; arriving
//! restores the scheduled activity.
//!
//! Tick-rate scaling (documented distances, hysteresis so NPCs never flap):
//! * **Near** — distance <= 25 m: every tick (interval 1).
//! * **Mid** — distance <= 75 m: every 4th tick (interval 4).
//! * **Far** — distance > 75 m: asleep (interval `None`, zero ticks).
//! Hysteresis margin is 5 m on every band edge: a Near NPC only drops to
//! Mid past 30 m and only returns below 20 m; a Mid NPC only sleeps past
//! 80 m and only wakes below 70 m.

use navmesh::{NavMesh, PathFollower, Vec2 as NavVec2};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PopulationError {
    #[error("schedule for NPC '{0}' has no rows")]
    EmptySchedule(String),
    #[error("schedule row start_minutes {0} is out of range 0..1440")]
    BadStartMinutes(u16),
    #[error("duplicate schedule row at {0} minutes")]
    DuplicateRow(u16),
    #[error("density per_100_sqm must be finite and >= 0, got {0}")]
    BadDensity(f32),
    #[error("region '{0}' has inverted bounds")]
    InvertedRegion(String),
    #[error("region '{0}' has non-finite bounds or ground area")]
    NonFiniteRegion(String),
}

/// A 3D position. Kept local (not engine-core's Vec3) so this crate has
/// no dependency on engine-core; the editor maps between the two.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    pub fn distance(&self, other: &Vec3) -> f32 {
        ((self.x - other.x).powi(2) + (self.y - other.y).powi(2) + (self.z - other.z).powi(2))
            .sqrt()
    }
}

/// Ambient behaviour — a dropdown enum. What an NPC does while its
/// schedule says it is free / wandering; the schedule activity is the
/// authoritative state, this is the flavour of how it is performed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmbientBehaviour {
    Idle,
    Wander,
    Patrol,
    Chat,
    Work,
    Browse,
}

impl AmbientBehaviour {
    /// Dropdown options: (value, label).
    pub fn options() -> &'static [(&'static str, &'static str)] {
        &[
            ("idle", "Idle"),
            ("wander", "Wander"),
            ("patrol", "Patrol"),
            ("chat", "Chat"),
            ("work", "Work"),
            ("browse", "Browse"),
        ]
    }
}

/// What an NPC is doing at a time of day — a dropdown enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Sleep,
    Eat,
    Work,
    Patrol,
    Socialize,
    Shop,
    Wander,
    Idle,
}

impl Activity {
    /// Dropdown options: (value, label).
    pub fn options() -> &'static [(&'static str, &'static str)] {
        &[
            ("sleep", "Sleep"),
            ("eat", "Eat"),
            ("work", "Work"),
            ("patrol", "Patrol"),
            ("socialize", "Socialize"),
            ("shop", "Shop"),
            ("wander", "Wander"),
            ("idle", "Idle"),
        ]
    }
}

/// One row of a daily schedule: from `start_minutes` (minutes after
/// midnight, 0..1440) the NPC does `activity` at `location` until the
/// next row starts. Rows must be sorted by `start_minutes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRow {
    pub start_minutes: u16,
    pub activity: Activity,
    /// Named place, e.g. "home", "market", "tavern". Free text in the
    /// model; the editor offers the region's named places as a dropdown.
    pub location: String,
}

impl ScheduleRow {
    pub fn new(start_minutes: u16, activity: Activity, location: impl Into<String>) -> Self {
        Self {
            start_minutes,
            activity,
            location: location.into(),
        }
    }
}

/// A daily schedule: a list of time -> activity rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub rows: Vec<ScheduleRow>,
}

static IDLE_ACTIVITY: Activity = Activity::Idle;

impl Schedule {
    /// Validate (non-empty, starts in range, no duplicate starts) and
    /// sort rows by start time.
    pub fn new(mut rows: Vec<ScheduleRow>) -> Result<Self, PopulationError> {
        if rows.is_empty() {
            return Err(PopulationError::EmptySchedule(String::new()));
        }
        rows.sort_by_key(|r| r.start_minutes);
        let mut prev: Option<u16> = None;
        for row in &rows {
            if row.start_minutes >= 1440 {
                return Err(PopulationError::BadStartMinutes(row.start_minutes));
            }
            if prev == Some(row.start_minutes) {
                return Err(PopulationError::DuplicateRow(row.start_minutes));
            }
            prev = Some(row.start_minutes);
        }
        Ok(Self { rows })
    }

    /// The activity (and location) in force at `minutes` past midnight.
    /// The last row whose start is <= `minutes` wins; before the first
    /// row the day wraps to the last row (the NPC was doing that since
    /// yesterday evening).
    pub fn activity_at(&self, minutes: u16) -> (&Activity, &str) {
        let minutes = minutes % 1440;
        let Some(current) = self.rows.iter().max_by_key(|row| row.start_minutes) else {
            return (&IDLE_ACTIVITY, "");
        };
        let current = self
            .rows
            .iter()
            .filter(|row| row.start_minutes <= minutes)
            .max_by_key(|row| row.start_minutes)
            .unwrap_or(current);
        (&current.activity, &current.location)
    }
}

/// A rectangular region of the world (axis-aligned box). Crowds spawn
/// inside it; NPCs name it as their home region.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub id: String,
    pub min: Vec3,
    pub max: Vec3,
}

impl Region {
    pub fn new(id: impl Into<String>, min: Vec3, max: Vec3) -> Result<Self, PopulationError> {
        let id = id.into();
        Self::validate_bounds(&id, min, max)?;
        Ok(Self { id, min, max })
    }

    fn validate_bounds(id: &str, min: Vec3, max: Vec3) -> Result<(), PopulationError> {
        if ![min.x, min.y, min.z, max.x, max.y, max.z]
            .iter()
            .all(|value| value.is_finite())
        {
            return Err(PopulationError::NonFiniteRegion(id.to_string()));
        }
        if min.x > max.x || min.y > max.y || min.z > max.z {
            return Err(PopulationError::InvertedRegion(id.to_string()));
        }
        let width = max.x - min.x;
        let depth = max.z - min.z;
        if !width.is_finite() || !depth.is_finite() || !(width * depth).is_finite() {
            return Err(PopulationError::NonFiniteRegion(id.to_string()));
        }
        Ok(())
    }

    fn has_valid_bounds(&self) -> bool {
        Self::validate_bounds(&self.id, self.min, self.max).is_ok()
    }

    pub fn contains(&self, p: &Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// Ground-plane area in square metres (x * z).
    pub fn area_sq_m(&self) -> f32 {
        (self.max.x - self.min.x) * (self.max.z - self.min.z)
    }
}

/// Crowd density parameters (editor dropdowns / number fields).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Density {
    /// NPCs per 100 m^2 of region ground area.
    pub per_100_sqm: f32,
    /// Hard cap on NPCs spawned in one region, whatever the density says.
    pub max_npcs: u32,
}

impl Density {
    pub fn new(per_100_sqm: f32, max_npcs: u32) -> Result<Self, PopulationError> {
        if !per_100_sqm.is_finite() || per_100_sqm < 0.0 {
            return Err(PopulationError::BadDensity(per_100_sqm));
        }
        Ok(Self {
            per_100_sqm,
            max_npcs,
        })
    }

    /// How many NPCs this density asks for in `region` (before the cap).
    pub fn count_for(&self, region: &Region) -> u32 {
        if !self.per_100_sqm.is_finite() || self.per_100_sqm < 0.0 || !region.has_valid_bounds() {
            return 0;
        }
        let area = region.area_sq_m();
        if !area.is_finite() || area < 0.0 {
            return 0;
        }
        let wanted = (area / 100.0 * self.per_100_sqm).floor() as u32;
        wanted.min(self.max_npcs)
    }
}

/// Default NPC walk speed, m/s (an unhurried walk).
pub const DEFAULT_WALK_SPEED_MPS: f32 = 1.4;
/// How close (m, ground plane) an NPC must get to its scheduled
/// location to count as arrived.
pub const ARRIVAL_RADIUS_M: f32 = 0.5;
/// Default seconds of game time per [`Population::step`] call
/// (20 Hz ambient tick). The caller sets [`Population::tick_dt_secs`]
/// to match its tick loop; walking distance per tick is
/// `walk_speed_mps * tick_dt_secs`.
pub const DEFAULT_TICK_DT_SECS: f32 = 1.0 / 20.0;

fn default_walk_speed() -> f32 {
    DEFAULT_WALK_SPEED_MPS
}

/// One NPC.
///
/// `PartialEq` is manual, not derived: the `follower` field holds a
/// `navmesh::PathFollower`, which does not implement `PartialEq`
/// (navmesh is read-only here), so equality compares the follower's
/// public fields (position, waypoints, speed, current) directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Npc {
    pub id: String,
    pub name: String,
    pub home_region: String,
    pub position: Vec3,
    pub schedule: Schedule,
    pub activity: Activity,
    pub location: String,
    pub ambient: AmbientBehaviour,
    /// Ticks this NPC has actually run (far/asleep NPCs stay at 0).
    pub ticks_run: u64,
    /// Current tick band (hysteresis state — see `TickScaler`).
    pub band: TickBand,
    /// Walk speed in m/s (ground plane). Used by [`Population::step`]
    /// to move the NPC toward its scheduled location.
    #[serde(default = "default_walk_speed")]
    pub walk_speed_mps: f32,
    /// Active walk, if the NPC is currently travelling to its
    /// scheduled location: waypoints from the navmesh (or a straight
    /// line when no navmesh is set) plus progress. `None` when the
    /// NPC is at its location or has nowhere to walk to.
    #[serde(default)]
    pub follower: Option<PathFollower>,
}

impl PartialEq for Npc {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.home_region == other.home_region
            && self.position == other.position
            && self.schedule == other.schedule
            && self.activity == other.activity
            && self.location == other.location
            && self.ambient == other.ambient
            && self.ticks_run == other.ticks_run
            && self.band == other.band
            && self.walk_speed_mps == other.walk_speed_mps
            && match (&self.follower, &other.follower) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.position == b.position
                        && a.waypoints == b.waypoints
                        && a.speed == b.speed
                        && a.current == b.current
                }
                _ => false,
            }
    }
}

impl Npc {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        home_region: impl Into<String>,
        position: Vec3,
        schedule: Schedule,
        ambient: AmbientBehaviour,
    ) -> Self {
        let (activity, location) = schedule.activity_at(0);
        let activity = *activity;
        let location = location.to_string();
        Self {
            id: id.into(),
            name: name.into(),
            home_region: home_region.into(),
            position,
            schedule,
            activity,
            location,
            ambient,
            ticks_run: 0,
            band: TickBand::Near,
            walk_speed_mps: DEFAULT_WALK_SPEED_MPS,
            follower: None,
        }
    }

    /// Advance the NPC through its day: set activity/location from the
    /// schedule at `minutes` past midnight. This only changes the
    /// schedule state — walking toward the location is
    /// [`Population::step`]'s job (it needs the location registry
    /// and the navmesh, which a bare NPC does not own).
    pub fn advance_to(&mut self, minutes: u16) {
        let (activity, location) = self.schedule.activity_at(minutes);
        self.activity = *activity;
        self.location = location.to_string();
    }
}

/// Tick-rate band for one NPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TickBand {
    Near,
    Mid,
    Far,
}

/// Distance-based tick scaling with hysteresis.
///
/// Documented distances: Near <= 25 m (every tick), Mid <= 75 m
/// (every 4th tick), Far > 75 m (asleep). Hysteresis margin 5 m, so a
/// band change needs the distance to cross the edge + margin, and the
/// return crossing is the edge - margin. An NPC hovering at 26 m does
/// not flap between Near and Mid every frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TickScaler {
    pub near_dist_m: f32,
    pub mid_dist_m: f32,
    pub hysteresis_m: f32,
    /// Tick interval for the Mid band (every Nth tick).
    pub mid_interval: u32,
}

impl Default for TickScaler {
    fn default() -> Self {
        Self {
            near_dist_m: 25.0,
            mid_dist_m: 75.0,
            hysteresis_m: 5.0,
            mid_interval: 4,
        }
    }
}

impl TickScaler {
    /// Band for `distance` given the NPC's current band (hysteresis).
    /// Settles in one call: a Near NPC 500 m away goes straight to
    /// Far (asleep), never via a one-tick Mid stop that would let it
    /// run a tick it should never have run.
    pub fn band_for(&self, distance: f32, current: TickBand) -> TickBand {
        if !distance.is_finite() {
            return TickBand::Far;
        }
        match current {
            TickBand::Near => {
                if distance > self.mid_dist_m + self.hysteresis_m {
                    TickBand::Far
                } else if distance > self.near_dist_m + self.hysteresis_m {
                    TickBand::Mid
                } else {
                    TickBand::Near
                }
            }
            TickBand::Mid => {
                if distance < self.near_dist_m - self.hysteresis_m {
                    TickBand::Near
                } else if distance > self.mid_dist_m + self.hysteresis_m {
                    TickBand::Far
                } else {
                    TickBand::Mid
                }
            }
            TickBand::Far => {
                if distance < self.near_dist_m - self.hysteresis_m {
                    TickBand::Near
                } else if distance < self.mid_dist_m - self.hysteresis_m {
                    TickBand::Mid
                } else {
                    TickBand::Far
                }
            }
        }
    }

    /// Tick interval for a band: `Some(1)` Near, `Some(mid_interval)`
    /// Mid, `None` Far (asleep — never ticked).
    pub fn interval(&self, band: TickBand) -> Option<u32> {
        match band {
            TickBand::Near => Some(1),
            TickBand::Mid => Some(self.mid_interval),
            TickBand::Far => None,
        }
    }

    /// Should an NPC in `band` run on global tick `tick`?
    pub fn should_tick(&self, band: TickBand, tick: u64) -> bool {
        match self.interval(band) {
            Some(n) => n > 0 && tick % u64::from(n) == 0,
            None => false,
        }
    }
}

/// Deterministic xorshift64 PRNG (no `rand` dependency — seeded
/// placement must reproduce exactly for a given seed).
fn next_random(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn random_f32(state: &mut u64) -> f32 {
    // Top 24 bits -> [0, 1).
    (next_random(state) >> 40) as f32 / 16_777_216.0
}

/// Seeded crowd spawner: places NPCs inside a region.
pub struct CrowdSpawner {
    pub density: Density,
}

impl CrowdSpawner {
    pub fn new(density: Density) -> Self {
        Self { density }
    }

    /// Spawn NPCs inside `region`. Count = density for the region's
    /// area, capped by `density.max_npcs`. Placement is uniform in the
    /// region bounds, deterministic for a given `seed`, at ground level
    /// (`region.min.y`). Spawned NPCs get a default day schedule
    /// (sleep 0–7h, work 7–17h, socialize 17–22h, sleep 22–24h) unless
    /// the caller replaces it.
    pub fn spawn(&self, region: &Region, seed: u64, name_prefix: &str) -> Vec<Npc> {
        let count = self.density.count_for(region);
        let mut state = if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        };
        let mut npcs = Vec::with_capacity(count as usize);
        for i in 0..count {
            let x = region.min.x + random_f32(&mut state) * (region.max.x - region.min.x);
            let z = region.min.z + random_f32(&mut state) * (region.max.z - region.min.z);
            let schedule = Schedule::new(vec![
                ScheduleRow::new(0, Activity::Sleep, "home"),
                ScheduleRow::new(7 * 60, Activity::Work, "workplace"),
                ScheduleRow::new(17 * 60, Activity::Socialize, "tavern"),
                ScheduleRow::new(22 * 60, Activity::Sleep, "home"),
            ])
            .expect("built-in default schedule is valid");
            npcs.push(Npc::new(
                format!("{name_prefix}-{i}"),
                format!("{name_prefix} {i}"),
                region.id.clone(),
                Vec3::new(x, region.min.y, z),
                schedule,
                AmbientBehaviour::Wander,
            ));
        }
        npcs
    }
}

/// The live population: all NPCs plus the scaler. `step` is the only
/// per-tick entry point — it updates each NPC's band from its distance
/// to the player and ticks only the NPCs that are due. A ticked NPC
/// also walks toward its scheduled location (see `locations` /
/// `navmesh`): schedule location names resolve to coordinates through
/// the named-location registry, and the walk follows the navmesh when
/// one is set (straight line when none is — the world is open ground
/// then). While travelling the NPC's activity reads `Wander`;
/// arriving restores the scheduled activity.
#[derive(Debug)]
pub struct Population {
    pub npcs: Vec<Npc>,
    pub scaler: TickScaler,
    /// Named locations: schedule location names ("home", "mill",
    /// "tavern") -> world coordinates. The editor fills this from the
    /// region's named places; a schedule name with no entry here is
    /// unresolvable and the NPC stays put.
    pub locations: HashMap<String, Vec3>,
    /// Navmesh the NPCs walk on (`None` = straight-line walking).
    /// Read-only use of the navmesh crate: paths come from
    /// `NavMesh::find_path`, movement from `PathFollower::advance`.
    pub navmesh: Option<NavMesh>,
    /// Seconds of game time per [`Population::step`] call; walking
    /// distance per tick is `walk_speed_mps * tick_dt_secs`.
    pub tick_dt_secs: f32,
}

impl Default for Population {
    fn default() -> Self {
        Self {
            npcs: Vec::new(),
            scaler: TickScaler::default(),
            locations: HashMap::new(),
            navmesh: None,
            tick_dt_secs: DEFAULT_TICK_DT_SECS,
        }
    }
}

impl Population {
    pub fn new(npcs: Vec<Npc>) -> Self {
        Self {
            npcs,
            scaler: TickScaler::default(),
            locations: HashMap::new(),
            navmesh: None,
            tick_dt_secs: DEFAULT_TICK_DT_SECS,
        }
    }

    /// Register (or move) a named location, e.g. `("mill", pos)`.
    /// Schedule rows naming it resolve to `pos` from the next tick.
    pub fn register_location(&mut self, name: impl Into<String>, position: Vec3) {
        self.locations.insert(name.into(), position);
    }

    /// Coordinates of a named location, if registered.
    pub fn location(&self, name: &str) -> Option<Vec3> {
        self.locations.get(name).copied()
    }

    /// Forget a named location; NPCs scheduled there stop walking.
    pub fn remove_location(&mut self, name: &str) -> Option<Vec3> {
        self.locations.remove(name)
    }

    /// Set the navmesh NPCs walk on (replaces any previous one).
    /// Active followers replan from their current positions on the next tick.
    pub fn set_navmesh(&mut self, mesh: NavMesh) {
        self.navmesh = Some(mesh);
        for npc in &mut self.npcs {
            npc.follower = None;
        }
    }

    /// Drop the navmesh: NPCs walk straight lines again.
    pub fn clear_navmesh(&mut self) {
        self.navmesh = None;
        for npc in &mut self.npcs {
            npc.follower = None;
        }
    }

    pub fn by_id(&mut self, id: &str) -> Option<&mut Npc> {
        self.npcs.iter_mut().find(|n| n.id == id)
    }

    /// Run one global tick. `tick` is the ever-increasing tick counter,
    /// `player_pos` the player's position, `minutes` the time of day.
    /// Near NPCs tick every call, Mid NPCs every 4th tick, Far NPCs
    /// never (their `ticks_run` stays put). Returns the number of NPCs
    /// ticked this call.
    pub fn step(&mut self, tick: u64, player_pos: &Vec3, minutes: u16) -> usize {
        let mut ticked = 0;
        for npc in &mut self.npcs {
            let distance = npc.position.distance(player_pos);
            npc.band = self.scaler.band_for(distance, npc.band);
            if self.scaler.should_tick(npc.band, tick) {
                npc.advance_to(minutes);
                walk_npc(
                    &self.navmesh,
                    &self.locations,
                    self.tick_dt_secs,
                    npc,
                    minutes,
                );
                npc.ticks_run = npc.ticks_run.saturating_add(1);
                ticked += 1;
            }
        }
        ticked
    }

    /// Serialisable snapshot of NPC last-known positions (for the
    /// `world-state` crate: keyed by NPC id).
    pub fn positions(&self) -> HashMap<String, Vec3> {
        self.npcs
            .iter()
            .map(|n| (n.id.clone(), n.position))
            .collect()
    }
}

/// Walk one NPC toward its current scheduled location for one tick.
///
/// * The location name (`npc.location`, set by `advance_to`) resolves
///   through `locations`; an unregistered name means the NPC stays
///   put (its `follower` is cleared — there is nowhere to walk to).
/// * A new walk is planned when there is no follower, or the
///   follower's goal is not the current location (the schedule moved
///   on). The path comes from the navmesh when one is set
///   (`NavMesh::find_path`); without a navmesh the path is a straight
///   line to the goal. An unreachable goal (navmesh reports no path)
///   leaves the NPC in place.
/// * While travelling the NPC's activity reads [`Activity::Wander`];
///   arriving (the follower reaches its final waypoint) clears the
///   follower and restores the scheduled activity for `minutes`.
/// * Movement is ground-plane only (`x`/`z`); `y` is untouched.
///   Distance per tick is `npc.walk_speed_mps * tick_dt_secs`.
fn walk_npc(
    navmesh: &Option<NavMesh>,
    locations: &HashMap<String, Vec3>,
    tick_dt_secs: f32,
    npc: &mut Npc,
    minutes: u16,
) {
    let Some(target) = locations.get(&npc.location).copied() else {
        npc.follower = None;
        return;
    };
    if !npc.walk_speed_mps.is_finite() || npc.walk_speed_mps <= 0.0 {
        // Cannot walk: stay put (no follower, scheduled activity).
        npc.follower = None;
        return;
    }
    let goal = NavVec2::new(target.x, target.z);
    let start = NavVec2::new(npc.position.x, npc.position.z);
    let goal_changed = match &npc.follower {
        None => true,
        Some(follower) => {
            follower.reached_goal()
                || follower
                    .waypoints
                    .last()
                    .copied()
                    .is_none_or(|last| last != goal)
        }
    };
    if goal_changed {
        if start.distance(goal) <= ARRIVAL_RADIUS_M {
            // Already there: no walk, scheduled activity stands.
            npc.follower = None;
            return;
        }
        let waypoints = match navmesh {
            Some(mesh) => match mesh.find_path(start, goal) {
                Ok(waypoints) => waypoints,
                Err(_) => {
                    // The old follower targets a different schedule row;
                    // do not leave it exposed as an active walk.
                    npc.follower = None;
                    return; // unreachable on the navmesh: stay put.
                }
            },
            None => vec![goal],
        };
        npc.follower = Some(PathFollower::new(start, waypoints, npc.walk_speed_mps));
        npc.activity = Activity::Wander;
    }
    if let Some(follower) = npc.follower.as_mut() {
        let arrived = follower.advance(tick_dt_secs.max(0.0));
        npc.position.x = follower.position.x;
        npc.position.z = follower.position.z;
        if arrived {
            npc.follower = None;
            let (activity, _) = npc.schedule.activity_at(minutes);
            npc.activity = *activity;
        } else {
            // Still travelling: the activity reads Wander every
            // tick, not just on the planning tick — `advance_to`
            // resets it to the scheduled activity each tick first.
            npc.activity = Activity::Wander;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day_schedule() -> Schedule {
        Schedule::new(vec![
            ScheduleRow::new(0, Activity::Sleep, "home"),
            ScheduleRow::new(420, Activity::Eat, "home"),
            ScheduleRow::new(480, Activity::Work, "mill"),
            ScheduleRow::new(1020, Activity::Socialize, "tavern"),
            ScheduleRow::new(1320, Activity::Sleep, "home"),
        ])
        .unwrap()
    }

    #[test]
    fn schedule_advances_npc_through_its_day() {
        let mut npc = Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        );
        // 06:00 — still the overnight Sleep row (row starting at 0).
        npc.advance_to(360);
        assert_eq!(npc.activity, Activity::Sleep);
        assert_eq!(npc.location, "home");
        // 07:00 — Eat.
        npc.advance_to(420);
        assert_eq!(npc.activity, Activity::Eat);
        // 08:00 — Work at the mill.
        npc.advance_to(480);
        assert_eq!(npc.activity, Activity::Work);
        assert_eq!(npc.location, "mill");
        // 17:00 — Socialize at the tavern.
        npc.advance_to(1020);
        assert_eq!(npc.activity, Activity::Socialize);
        // 22:00 — Sleep again.
        npc.advance_to(1320);
        assert_eq!(npc.activity, Activity::Sleep);
        // 23:59 — still asleep (last row wins to midnight).
        npc.advance_to(1439);
        assert_eq!(npc.activity, Activity::Sleep);
    }

    #[test]
    fn schedule_rejects_empty_duplicate_and_out_of_range_rows() {
        let error = Schedule::new(vec![]).unwrap_err();
        assert!(matches!(error, PopulationError::EmptySchedule(_)));
        assert_eq!(error.to_string(), "schedule for NPC '' has no rows");
        assert!(matches!(
            Schedule::new(vec![
                ScheduleRow::new(0, Activity::Sleep, "home"),
                ScheduleRow::new(0, Activity::Work, "mill"),
            ]),
            Err(PopulationError::DuplicateRow(0))
        ));
        assert!(matches!(
            Schedule::new(vec![ScheduleRow::new(1440, Activity::Sleep, "home")]),
            Err(PopulationError::BadStartMinutes(1440))
        ));
    }

    #[test]
    fn schedule_rows_need_not_be_given_sorted() {
        let s = Schedule::new(vec![
            ScheduleRow::new(480, Activity::Work, "mill"),
            ScheduleRow::new(0, Activity::Sleep, "home"),
        ])
        .unwrap();
        assert_eq!(s.activity_at(60).0, &Activity::Sleep);
        assert_eq!(s.activity_at(500).0, &Activity::Work);
    }

    #[test]
    fn activity_at_handles_unsorted_public_rows() {
        let schedule = Schedule {
            rows: vec![
                ScheduleRow::new(480, Activity::Work, "mill"),
                ScheduleRow::new(0, Activity::Sleep, "home"),
            ],
        };

        assert_eq!(schedule.activity_at(500), (&Activity::Work, "mill"));
    }

    #[test]
    fn spawner_respects_density_and_region_bounds() {
        let region = Region::new(
            "market",
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(20.0, 0.0, 50.0),
        )
        .unwrap();
        // 1000 m^2 at 2 per 100 m^2 -> 20 NPCs.
        let spawner = CrowdSpawner::new(Density::new(2.0, 100).unwrap());
        let npcs = spawner.spawn(&region, 42, "villager");
        assert_eq!(npcs.len(), 20);
        for npc in &npcs {
            assert!(
                region.contains(&npc.position),
                "spawned outside region: {:?}",
                npc.position
            );
            assert_eq!(npc.home_region, "market");
        }
        // Same seed -> identical placement (deterministic).
        let again = spawner.spawn(&region, 42, "villager");
        assert_eq!(
            npcs.iter().map(|n| n.position).collect::<Vec<_>>(),
            again.iter().map(|n| n.position).collect::<Vec<_>>()
        );
        // Different seed -> different placement.
        let other = spawner.spawn(&region, 7, "villager");
        assert_ne!(npcs[0].position, other[0].position);
    }

    #[test]
    fn spawner_respects_max_cap_and_zero_density() {
        let region = Region::new(
            "plaza",
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 0.0, 100.0),
        )
        .unwrap();
        // 10_000 m^2 at 5 per 100 -> 500 wanted, capped at 30.
        let spawner = CrowdSpawner::new(Density::new(5.0, 30).unwrap());
        assert_eq!(spawner.spawn(&region, 1, "crowd").len(), 30);
        let empty = CrowdSpawner::new(Density::new(0.0, 30).unwrap());
        assert_eq!(empty.spawn(&region, 1, "crowd").len(), 0);
    }

    #[test]
    fn zero_mid_interval_does_not_panic_or_tick_mid_band() {
        let scaler = TickScaler {
            mid_interval: 0,
            ..TickScaler::default()
        };
        assert_eq!(scaler.interval(TickBand::Mid), Some(0));
        assert!(!scaler.should_tick(TickBand::Mid, 0));
    }

    #[test]
    fn region_rejects_nonfinite_bounds() {
        assert!(matches!(
            Region::new(
                "nan",
                Vec3::new(f32::NAN, 0.0, 0.0),
                Vec3::new(1.0, 1.0, 1.0)
            ),
            Err(PopulationError::NonFiniteRegion(_))
        ));
        assert!(matches!(
            Region::new(
                "inf",
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(f32::INFINITY, 1.0, 1.0)
            ),
            Err(PopulationError::NonFiniteRegion(_))
        ));
    }

    #[test]
    fn region_and_density_reject_overflowing_inputs_without_large_spawns() {
        assert!(matches!(
            Region::new(
                "huge",
                Vec3::new(-f32::MAX, 0.0, -f32::MAX),
                Vec3::new(f32::MAX, 0.0, f32::MAX)
            ),
            Err(PopulationError::NonFiniteRegion(_))
        ));
        assert!(Density::new(f32::INFINITY, 100).is_err());
        assert!(Density::new(f32::NAN, 100).is_err());
        assert!(Density::new(-1.0, 100).is_err());

        let malformed_region = Region {
            id: "malformed".to_string(),
            min: Vec3::new(-f32::MAX, 0.0, -f32::MAX),
            max: Vec3::new(f32::MAX, 0.0, f32::MAX),
        };
        let malformed_density = Density {
            per_100_sqm: f32::INFINITY,
            max_npcs: u32::MAX,
        };
        assert_eq!(malformed_density.count_for(&malformed_region), 0);
        let valid_density = Density::new(2.0, u32::MAX).unwrap();
        assert_eq!(valid_density.count_for(&malformed_region), 0);

        let inverted_vertical_bounds = Region {
            id: "inverted-y".to_string(),
            min: Vec3::new(0.0, 10.0, 0.0),
            max: Vec3::new(20.0, 0.0, 50.0),
        };
        assert_eq!(valid_density.count_for(&inverted_vertical_bounds), 0);
        assert!(CrowdSpawner::new(valid_density)
            .spawn(&inverted_vertical_bounds, 42, "invalid")
            .is_empty());
    }

    #[test]
    fn tick_scaler_gives_documented_rates_at_documented_distances() {
        let scaler = TickScaler::default();
        // Fresh (Near) NPC at 10 m stays Near, interval 1.
        assert_eq!(scaler.band_for(10.0, TickBand::Near), TickBand::Near);
        assert_eq!(scaler.interval(TickBand::Near), Some(1));
        // At 50 m it drops to Mid, interval 4.
        assert_eq!(scaler.band_for(50.0, TickBand::Near), TickBand::Mid);
        assert_eq!(scaler.interval(TickBand::Mid), Some(4));
        // At 100 m it sleeps, interval None.
        assert_eq!(scaler.band_for(100.0, TickBand::Mid), TickBand::Far);
        assert_eq!(scaler.interval(TickBand::Far), None);
        // should_tick: Near every tick, Mid every 4th, Far never.
        assert!((0..8).all(|t| scaler.should_tick(TickBand::Near, t)));
        assert_eq!(
            (0..8)
                .filter(|t| scaler.should_tick(TickBand::Mid, *t))
                .collect::<Vec<_>>(),
            vec![0, 4]
        );
        assert!((0..8).all(|t| !scaler.should_tick(TickBand::Far, t)));
    }

    #[test]
    fn default_population_uses_documented_scaler_and_ticks_mid_npc() {
        let mut pop = Population::default();
        assert_eq!(pop.scaler, TickScaler::default());
        pop.npcs.push(Npc::new(
            "mid",
            "Mid",
            "village",
            Vec3::new(50.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Idle,
        ));

        assert_eq!(pop.step(0, &Vec3::new(0.0, 0.0, 0.0), 480), 1);
        assert_eq!(pop.npcs[0].band, TickBand::Mid);
        assert_eq!(pop.npcs[0].ticks_run, 1);
    }

    #[test]
    fn tick_scaler_hysteresis_prevents_flapping() {
        let scaler = TickScaler::default();
        // Near edge is 25 m, margin 5 m: 27 m stays Near, 31 m drops to Mid.
        assert_eq!(scaler.band_for(27.0, TickBand::Near), TickBand::Near);
        assert_eq!(scaler.band_for(31.0, TickBand::Near), TickBand::Mid);
        // Coming back: 23 m stays Mid, 19 m returns to Near.
        assert_eq!(scaler.band_for(23.0, TickBand::Mid), TickBand::Mid);
        assert_eq!(scaler.band_for(19.0, TickBand::Mid), TickBand::Near);
        // Far edge is 75 m: 78 m stays Mid, 81 m sleeps; wakes only below 70 m.
        assert_eq!(scaler.band_for(78.0, TickBand::Mid), TickBand::Mid);
        assert_eq!(scaler.band_for(81.0, TickBand::Mid), TickBand::Far);
        assert_eq!(scaler.band_for(72.0, TickBand::Far), TickBand::Far);
        assert_eq!(scaler.band_for(69.0, TickBand::Far), TickBand::Mid);
        // A far-away NPC settles straight to Far in one call — it
        // never passes through Mid and never runs a stray tick.
        assert_eq!(scaler.band_for(500.0, TickBand::Near), TickBand::Far);
        // ... and a Far NPC walking right up to the player wakes
        // straight to Near.
        assert_eq!(scaler.band_for(10.0, TickBand::Far), TickBand::Near);
    }

    #[test]
    fn nonfinite_distances_fail_closed_to_far_without_ticking() {
        let scaler = TickScaler::default();
        assert_eq!(scaler.band_for(f32::NAN, TickBand::Near), TickBand::Far);
        assert_eq!(
            scaler.band_for(f32::INFINITY, TickBand::Near),
            TickBand::Far
        );
        assert_eq!(scaler.band_for(f32::NAN, TickBand::Far), TickBand::Far);

        let mut pop = Population::new(vec![Npc::new(
            "malformed",
            "Malformed",
            "v",
            Vec3::new(0.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Idle,
        )]);
        assert_eq!(pop.step(0, &Vec3::new(f32::NAN, 0.0, 0.0), 480), 0);
        assert_eq!(pop.npcs[0].band, TickBand::Far);
        assert_eq!(pop.npcs[0].ticks_run, 0);
    }

    #[test]
    fn far_npcs_accumulate_zero_ticks_near_tick_every_tick_mid_every_fourth() {
        let mut pop = Population::new(vec![
            Npc::new(
                "near",
                "Near",
                "v",
                Vec3::new(0.0, 0.0, 0.0),
                day_schedule(),
                AmbientBehaviour::Idle,
            ),
            Npc::new(
                "mid",
                "Mid",
                "v",
                Vec3::new(50.0, 0.0, 0.0),
                day_schedule(),
                AmbientBehaviour::Idle,
            ),
            Npc::new(
                "far",
                "Far",
                "v",
                Vec3::new(500.0, 0.0, 0.0),
                day_schedule(),
                AmbientBehaviour::Idle,
            ),
        ]);
        let player = Vec3::new(0.0, 0.0, 0.0);
        for tick in 0..100u64 {
            pop.step(tick, &player, 600);
        }
        let ticks: HashMap<&str, u64> = pop
            .npcs
            .iter()
            .map(|n| (n.id.as_str(), n.ticks_run))
            .collect();
        assert_eq!(ticks["near"], 100, "near NPC must tick every tick");
        assert_eq!(ticks["mid"], 25, "mid NPC must tick every 4th tick");
        assert_eq!(ticks["far"], 0, "far NPC must accumulate zero ticks");
        assert_eq!(pop.npcs[2].band, TickBand::Far);
    }

    #[test]
    fn npc_walks_toward_its_scheduled_location_over_ticks() {
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 1.0;
        pop.npcs[0].walk_speed_mps = 1.0;
        pop.register_location("mill", Vec3::new(10.0, 0.0, 0.0));
        let player = Vec3::new(0.0, 0.0, 0.0);
        // 08:00 is Work at the mill, 10 m away.
        let start = pop.npcs[0].position;
        for tick in 0..5u64 {
            pop.step(tick, &player, 480);
        }
        let pos = pop.npcs[0].position;
        assert!(
            (pos.x - 5.0).abs() < 1e-5,
            "after 5 ticks at 1 m/s the NPC must be 5 m toward the mill: {pos:?}"
        );
        assert!((pos.z - start.z).abs() < 1e-5);
        assert_eq!(
            pop.npcs[0].activity,
            Activity::Wander,
            "travelling reads Wander"
        );
        assert!(pop.npcs[0].follower.is_some(), "a walk is in progress");
        // Five more ticks: arrival switches the activity to Work.
        for tick in 5..10u64 {
            pop.step(tick, &player, 480);
        }
        let pos = pop.npcs[0].position;
        assert!((pos.x - 10.0).abs() < 1e-5, "arrived at the mill: {pos:?}");
        assert_eq!(
            pop.npcs[0].activity,
            Activity::Work,
            "arriving restores Work"
        );
        assert!(pop.npcs[0].follower.is_none(), "walk is done");
        // And it stays there on further ticks.
        pop.step(10, &player, 480);
        assert!((pop.npcs[0].position.x - 10.0).abs() < 1e-5);
    }

    #[test]
    fn npc_walks_around_an_obstacle_on_the_navmesh() {
        use navmesh::{NavmeshBuilder, Rect};
        // Open ground 0..20, with a 2x4 block across the straight
        // path from (0, 10) to (20, 10).
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 20.0, 20.0))
            .obstacle(Rect::new(9.0, 8.0, 11.0, 12.0))
            .build()
            .unwrap();
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.5, 0.0, 10.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 0.5;
        pop.npcs[0].walk_speed_mps = 2.0;
        pop.set_navmesh(mesh);
        pop.register_location("mill", Vec3::new(19.5, 0.0, 10.0));
        let player = Vec3::new(10.0, 0.0, 10.0);
        let mut max_detour: f32 = 0.0;
        let mut entered_obstacle = false;
        for tick in 0..60u64 {
            pop.step(tick, &player, 480);
            let p = pop.npcs[0].position;
            max_detour = max_detour.max((p.z - 10.0).abs());
            if p.x > 9.0 && p.x < 11.0 && p.z > 8.0 && p.z < 12.0 {
                entered_obstacle = true;
            }
            if pop.npcs[0].follower.is_none() {
                break;
            }
        }
        assert!(!entered_obstacle, "the walk must never cross the obstacle");
        assert!(
            max_detour > 0.5,
            "the path must detour around the block (max |dz| = {max_detour})"
        );
        let pos = pop.npcs[0].position;
        assert!(
            (pos.x - 19.5).abs() < 1e-5 && (pos.z - 10.0).abs() < 1e-5,
            "arrived at the mill around the obstacle: {pos:?}"
        );
        assert_eq!(pop.npcs[0].activity, Activity::Work);
    }

    #[test]
    fn npc_with_unreachable_or_unknown_location_stays_put() {
        use navmesh::{NavmeshBuilder, Rect};
        // A wall sealing the ground in two: the mill is unreachable.
        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 20.0, 20.0))
            .obstacle(Rect::new(9.0, 0.0, 11.0, 20.0))
            .build()
            .unwrap();
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.5, 0.0, 10.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 1.0;
        pop.set_navmesh(mesh);
        pop.register_location("mill", Vec3::new(19.5, 0.0, 10.0));
        let player = Vec3::new(0.0, 0.0, 0.0);
        for tick in 0..5u64 {
            pop.step(tick, &player, 480);
        }
        assert_eq!(
            pop.npcs[0].position,
            Vec3::new(0.5, 0.0, 10.0),
            "no path across the wall: stays put"
        );
        assert!(pop.npcs[0].follower.is_none());
        assert_eq!(pop.npcs[0].activity, Activity::Work);

        // Unknown location name (never registered): also stays put.
        let mut pop2 = Population::new(vec![Npc::new(
            "n2",
            "Joren",
            "village",
            Vec3::new(0.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop2.tick_dt_secs = 1.0;
        for tick in 0..5u64 {
            pop2.step(tick, &player, 480);
        }
        assert_eq!(pop2.npcs[0].position, Vec3::new(0.0, 0.0, 0.0));
    }

    #[test]
    fn unreachable_schedule_change_discards_the_old_follower() {
        use navmesh::{NavmeshBuilder, Rect};

        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 20.0, 20.0))
            .obstacle(Rect::new(9.0, 0.0, 11.0, 20.0))
            .build()
            .unwrap();
        let schedule = Schedule::new(vec![
            ScheduleRow::new(0, Activity::Sleep, "home"),
            ScheduleRow::new(480, Activity::Work, "mill"),
            ScheduleRow::new(600, Activity::Socialize, "tavern"),
        ])
        .unwrap();
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.5, 0.0, 10.0),
            schedule,
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 1.0;
        pop.set_navmesh(mesh);
        pop.register_location("mill", Vec3::new(7.0, 0.0, 10.0));
        pop.register_location("tavern", Vec3::new(19.5, 0.0, 10.0));
        let player = Vec3::new(0.0, 0.0, 0.0);

        pop.step(0, &player, 480);
        assert!(
            pop.npcs[0].follower.is_some(),
            "the mill route is reachable"
        );
        let position = pop.npcs[0].position;

        pop.step(1, &player, 600);
        assert_eq!(pop.npcs[0].position, position);
        assert!(
            pop.npcs[0].follower.is_none(),
            "a failed replan must discard the follower for the obsolete mill route"
        );
        assert_eq!(pop.npcs[0].activity, Activity::Socialize);

        pop.step(2, &player, 600);
        assert_eq!(pop.npcs[0].position, position);
        assert!(pop.npcs[0].follower.is_none());
        assert_eq!(pop.npcs[0].activity, Activity::Socialize);
    }

    #[test]
    fn replacing_navmesh_replans_active_npc_followers() {
        use navmesh::{NavmeshBuilder, Rect};

        let bounds = Rect::new(0.0, 0.0, 20.0, 20.0);
        let open_mesh = NavmeshBuilder::new(bounds).build().unwrap();
        let blocked_mesh = NavmeshBuilder::new(bounds)
            .obstacle(Rect::new(9.0, 8.0, 11.0, 12.0))
            .build()
            .unwrap();
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.5, 0.0, 10.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 0.5;
        pop.npcs[0].walk_speed_mps = 2.0;
        pop.set_navmesh(open_mesh);
        pop.register_location("mill", Vec3::new(19.5, 0.0, 10.0));
        let player = Vec3::new(0.0, 0.0, 0.0);

        pop.step(0, &player, 480);
        assert!(
            pop.npcs[0].follower.is_some(),
            "the initial route is active"
        );
        pop.set_navmesh(blocked_mesh);
        assert!(
            pop.npcs[0].follower.is_none(),
            "replacing the mesh invalidates the old route immediately"
        );

        let mut entered_obstacle = false;
        let mut max_detour: f32 = 0.0;
        for tick in 1..80u64 {
            pop.step(tick, &player, 480);
            let p = pop.npcs[0].position;
            max_detour = max_detour.max((p.z - 10.0).abs());
            if p.x > 9.0 && p.x < 11.0 && p.z > 8.0 && p.z < 12.0 {
                entered_obstacle = true;
            }
            if pop.npcs[0].follower.is_none() {
                break;
            }
        }
        assert!(
            !entered_obstacle,
            "the replanned route avoids the new obstacle"
        );
        assert!(
            max_detour > 0.5,
            "the new route must detour around the obstacle"
        );
        assert!((pop.npcs[0].position.x - 19.5).abs() < 1e-5);
    }

    #[test]
    fn clearing_navmesh_replans_active_npc_on_a_direct_route() {
        use navmesh::{NavmeshBuilder, Rect};

        let mesh = NavmeshBuilder::new(Rect::new(0.0, 0.0, 20.0, 20.0))
            .obstacle(Rect::new(9.0, 8.0, 11.0, 12.0))
            .build()
            .unwrap();
        let mut pop = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(0.5, 0.0, 10.0),
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        pop.tick_dt_secs = 0.5;
        pop.npcs[0].walk_speed_mps = 2.0;
        pop.set_navmesh(mesh);
        pop.register_location("mill", Vec3::new(19.5, 0.0, 10.0));
        let player = Vec3::new(0.0, 0.0, 0.0);
        pop.step(0, &player, 480);
        assert!(pop.npcs[0].follower.is_some());
        let current = pop.npcs[0].position;

        pop.clear_navmesh();
        assert!(pop.npcs[0].follower.is_none());
        let mut reference = Population::new(vec![Npc::new(
            "n1",
            "Mara",
            "village",
            current,
            day_schedule(),
            AmbientBehaviour::Wander,
        )]);
        reference.tick_dt_secs = 0.5;
        reference.npcs[0].walk_speed_mps = 2.0;
        reference.register_location("mill", Vec3::new(19.5, 0.0, 10.0));

        pop.step(1, &player, 480);
        reference.step(1, &player, 480);
        assert_eq!(
            pop.npcs[0].position, reference.npcs[0].position,
            "cleared navigation follows the same direct route as no navmesh"
        );
    }

    #[test]
    fn population_step_advances_schedule_only_for_ticked_npcs() {
        let mut pop = Population::new(vec![Npc::new(
            "far",
            "Far",
            "v",
            Vec3::new(500.0, 0.0, 0.0),
            day_schedule(),
            AmbientBehaviour::Idle,
        )]);
        // 08:00 is Work, but the far NPC never ticks so it keeps its
        // 00:00 activity (Sleep).
        pop.step(0, &Vec3::new(0.0, 0.0, 0.0), 480);
        assert_eq!(pop.npcs[0].activity, Activity::Sleep);
        assert_eq!(pop.npcs[0].ticks_run, 0);
    }

    #[test]
    fn serde_round_trip_for_npc_and_schedule() {
        let npc = Npc::new(
            "n1",
            "Mara",
            "village",
            Vec3::new(1.0, 0.0, 2.0),
            day_schedule(),
            AmbientBehaviour::Chat,
        );
        let json = serde_json::to_string(&npc).unwrap();
        let back: Npc = serde_json::from_str(&json).unwrap();
        assert_eq!(npc, back);
    }
}
