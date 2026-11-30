//! STANBEYOND Spark — platform-services (Round 5, item 45)
//!
//! Platform services + monetization as OPTIONAL PLUGINS:
//! Steam/itch achievements, leaderboards, cloud saves, ads, IAP.
//!
//! # OFF BY DEFAULT — binding rule (Stanley 2026-11-27)
//!
//! Every service is DISABLED unless the user explicitly opts in,
//! per service, in the editor (checkboxes) or in the exported
//! game's settings. While disabled, calls are no-ops (achievements
//! / leaderboards) or return [`ServiceError::NotConfigured`]
//! (cloud saves / ads / IAP) — and NEVER reach a network. There is
//! no real Steam/itch/ads network code anywhere in this crate:
//! the only backends shipped are in-memory mocks for tests. A real
//! backend is a future plugin that implements the traits in this
//! file; until one is registered, nothing leaves the machine.
//!
//! NEVER call a real Steam/itch/ads network in v0.1.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ServiceError {
    #[error("service '{0}' is not configured: no backend registered / not enabled")]
    NotConfigured(String),
    #[error("service '{0}' failed: {1}")]
    Failed(String, String),
}

pub type ServiceResult<T> = Result<T, ServiceError>;

/// Which service a call belongs to (for errors + registry keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceKind {
    Achievements,
    Leaderboards,
    CloudSaves,
    Ads,
    Iap,
}

impl ServiceKind {
    pub fn all() -> &'static [ServiceKind] {
        &[
            ServiceKind::Achievements,
            ServiceKind::Leaderboards,
            ServiceKind::CloudSaves,
            ServiceKind::Ads,
            ServiceKind::Iap,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            ServiceKind::Achievements => "Achievements",
            ServiceKind::Leaderboards => "Leaderboards",
            ServiceKind::CloudSaves => "Cloud Saves",
            ServiceKind::Ads => "Ads",
            ServiceKind::Iap => "In-App Purchases",
        }
    }
}

/// Which backend (if any) serves a service. `None` is the default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    None,
    /// In-memory mock (tests / local dev only — no network).
    MockSteam,
    /// In-memory mock (tests / local dev only — no network).
    MockItch,
    /// A named third-party plugin backend (future; no network
    /// code exists for any `Custom` backend in v0.1).
    Custom(String),
}

// ---------------------------------------------------------------------------
// Service traits — one per service. Every trait has a disabled/no-op
// implementation as the DEFAULT (see `Disabled*` below).
// ---------------------------------------------------------------------------

pub trait Achievements {
    /// Unlock an achievement. Ok(true) = newly unlocked,
    /// Ok(false) = already unlocked OR service disabled (no-op).
    fn unlock(&mut self, achievement_id: &str) -> ServiceResult<bool>;
    fn is_unlocked(&self, achievement_id: &str) -> bool;
    fn unlocked_ids(&self) -> Vec<String>;
}

pub trait Leaderboards {
    /// Submit a score. Disabled = no-op Ok(()), score discarded.
    fn submit_score(&mut self, board_id: &str, player: &str, score: i64) -> ServiceResult<()>;
    /// Top `limit` scores for a board, best first. Disabled = empty.
    fn top_scores(&self, board_id: &str, limit: usize) -> Vec<(String, i64)>;
}

pub trait CloudSaves {
    /// Store a named save blob. Disabled = NotConfigured.
    fn save(&mut self, slot: &str, data: &[u8]) -> ServiceResult<()>;
    /// Load a named save blob. Disabled = NotConfigured;
    /// enabled but missing slot = Ok(None).
    fn load(&self, slot: &str) -> ServiceResult<Option<Vec<u8>>>;
    fn delete(&mut self, slot: &str) -> ServiceResult<()>;
    fn list_slots(&self) -> Vec<String>;
}

pub trait Ads {
    /// Show an ad. Disabled = NotConfigured. The mock returns
    /// `Shown` without showing anything real.
    fn show_ad(&mut self, placement: &str) -> ServiceResult<AdResult>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdResult {
    Shown,
    Skipped,
    Failed,
}

pub trait Iap {
    /// Buy a product. Disabled = NotConfigured.
    fn purchase(&mut self, product_id: &str) -> ServiceResult<PurchaseResult>;
    fn owns(&self, product_id: &str) -> bool;
    fn owned_products(&self) -> Vec<String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PurchaseResult {
    Purchased,
    AlreadyOwned,
    Cancelled,
}

// ---------------------------------------------------------------------------
// Disabled (no-op) implementations — the DEFAULT for every service.
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct DisabledAchievements;
impl Achievements for DisabledAchievements {
    fn unlock(&mut self, _id: &str) -> ServiceResult<bool> {
        Ok(false)
    }
    fn is_unlocked(&self, _id: &str) -> bool {
        false
    }
    fn unlocked_ids(&self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Debug, Default)]
pub struct DisabledLeaderboards;
impl Leaderboards for DisabledLeaderboards {
    fn submit_score(&mut self, _board: &str, _player: &str, _score: i64) -> ServiceResult<()> {
        Ok(())
    }
    fn top_scores(&self, _board: &str, _limit: usize) -> Vec<(String, i64)> {
        Vec::new()
    }
}

#[derive(Debug, Default)]
pub struct DisabledCloudSaves;
impl CloudSaves for DisabledCloudSaves {
    fn save(&mut self, _slot: &str, _data: &[u8]) -> ServiceResult<()> {
        Err(ServiceError::NotConfigured("cloud_saves".to_string()))
    }
    fn load(&self, _slot: &str) -> ServiceResult<Option<Vec<u8>>> {
        Err(ServiceError::NotConfigured("cloud_saves".to_string()))
    }
    fn delete(&mut self, _slot: &str) -> ServiceResult<()> {
        Err(ServiceError::NotConfigured("cloud_saves".to_string()))
    }
    fn list_slots(&self) -> Vec<String> {
        Vec::new()
    }
}

#[derive(Debug, Default)]
pub struct DisabledAds;
impl Ads for DisabledAds {
    fn show_ad(&mut self, _placement: &str) -> ServiceResult<AdResult> {
        Err(ServiceError::NotConfigured("ads".to_string()))
    }
}

#[derive(Debug, Default)]
pub struct DisabledIap;
impl Iap for DisabledIap {
    fn purchase(&mut self, _product: &str) -> ServiceResult<PurchaseResult> {
        Err(ServiceError::NotConfigured("iap".to_string()))
    }
    fn owns(&self, _product: &str) -> bool {
        false
    }
    fn owned_products(&self) -> Vec<String> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Mock backends (in-memory only — no network, ever). One mock type
// implements all five traits so a test can enable "Steam" or "itch"
// and exercise the whole surface.
// ---------------------------------------------------------------------------

/// In-memory mock backend. `name` is "steam" or "itch" (or any
/// label a test chooses); it changes nothing about behaviour —
/// both mocks are the same in-memory store, because no real
/// platform behaviour is being emulated beyond storage.
#[derive(Debug, Default)]
pub struct MockBackend {
    pub name: String,
    achievements: HashMap<String, bool>,
    leaderboards: HashMap<String, Vec<(String, i64)>>,
    cloud_saves: HashMap<String, Vec<u8>>,
    owned_products: HashMap<String, bool>,
}

impl MockBackend {
    pub fn steam() -> Self {
        Self {
            name: "steam".to_string(),
            ..Default::default()
        }
    }
    pub fn itch() -> Self {
        Self {
            name: "itch".to_string(),
            ..Default::default()
        }
    }
}

impl Achievements for MockBackend {
    fn unlock(&mut self, id: &str) -> ServiceResult<bool> {
        if self.achievements.get(id).copied().unwrap_or(false) {
            Ok(false)
        } else {
            self.achievements.insert(id.to_string(), true);
            Ok(true)
        }
    }
    fn is_unlocked(&self, id: &str) -> bool {
        self.achievements.get(id).copied().unwrap_or(false)
    }
    fn unlocked_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .achievements
            .iter()
            .filter(|(_, v)| **v)
            .map(|(k, _)| k.clone())
            .collect();
        ids.sort();
        ids
    }
}

impl Leaderboards for MockBackend {
    fn submit_score(&mut self, board: &str, player: &str, score: i64) -> ServiceResult<()> {
        let entry = self.leaderboards.entry(board.to_string()).or_default();
        entry.push((player.to_string(), score));
        entry.sort_by(|a, b| b.1.cmp(&a.1));
        Ok(())
    }
    fn top_scores(&self, board: &str, limit: usize) -> Vec<(String, i64)> {
        self.leaderboards
            .get(board)
            .map(|v| v.iter().take(limit).cloned().collect())
            .unwrap_or_default()
    }
}

impl CloudSaves for MockBackend {
    fn save(&mut self, slot: &str, data: &[u8]) -> ServiceResult<()> {
        self.cloud_saves.insert(slot.to_string(), data.to_vec());
        Ok(())
    }
    fn load(&self, slot: &str) -> ServiceResult<Option<Vec<u8>>> {
        Ok(self.cloud_saves.get(slot).cloned())
    }
    fn delete(&mut self, slot: &str) -> ServiceResult<()> {
        self.cloud_saves.remove(slot);
        Ok(())
    }
    fn list_slots(&self) -> Vec<String> {
        let mut slots: Vec<String> = self.cloud_saves.keys().cloned().collect();
        slots.sort();
        slots
    }
}

impl Ads for MockBackend {
    fn show_ad(&mut self, _placement: &str) -> ServiceResult<AdResult> {
        // Mock: records nothing, shows nothing real.
        Ok(AdResult::Shown)
    }
}

impl Iap for MockBackend {
    fn purchase(&mut self, product_id: &str) -> ServiceResult<PurchaseResult> {
        if self
            .owned_products
            .get(product_id)
            .copied()
            .unwrap_or(false)
        {
            Ok(PurchaseResult::AlreadyOwned)
        } else {
            self.owned_products.insert(product_id.to_string(), true);
            Ok(PurchaseResult::Purchased)
        }
    }
    fn owns(&self, product_id: &str) -> bool {
        self.owned_products
            .get(product_id)
            .copied()
            .unwrap_or(false)
    }
    fn owned_products(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .owned_products
            .iter()
            .filter(|(_, v)| **v)
            .map(|(k, _)| k.clone())
            .collect();
        ids.sort();
        ids
    }
}

// ---------------------------------------------------------------------------
// Registry — register/enable per service, all OFF by default.
// ---------------------------------------------------------------------------

/// One service's state in the registry: enabled flag + backend.
/// A service only does real work when BOTH `enabled` is true AND
/// a backend is present. Enabling a service with the mock backend
/// is the explicit opt-in the editor UI performs per checkbox.
pub struct ServiceRegistry {
    achievements: Option<Box<dyn Achievements>>,
    achievements_enabled: bool,
    achievements_backend: BackendKind,
    leaderboards: Option<Box<dyn Leaderboards>>,
    leaderboards_enabled: bool,
    leaderboards_backend: BackendKind,
    cloud_saves: Option<Box<dyn CloudSaves>>,
    cloud_saves_enabled: bool,
    cloud_saves_backend: BackendKind,
    ads: Option<Box<dyn Ads>>,
    ads_enabled: bool,
    ads_backend: BackendKind,
    iap: Option<Box<dyn Iap>>,
    iap_enabled: bool,
    iap_backend: BackendKind,
}

impl Default for ServiceRegistry {
    /// All services OFF, no backends — the binding default.
    fn default() -> Self {
        Self {
            achievements: None,
            achievements_enabled: false,
            achievements_backend: BackendKind::None,
            leaderboards: None,
            leaderboards_enabled: false,
            leaderboards_backend: BackendKind::None,
            cloud_saves: None,
            cloud_saves_enabled: false,
            cloud_saves_backend: BackendKind::None,
            ads: None,
            ads_enabled: false,
            ads_backend: BackendKind::None,
            iap: None,
            iap_enabled: false,
            iap_backend: BackendKind::None,
        }
    }
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Is this service enabled (opted in) right now?
    pub fn is_enabled(&self, kind: ServiceKind) -> bool {
        match kind {
            ServiceKind::Achievements => self.achievements_enabled,
            ServiceKind::Leaderboards => self.leaderboards_enabled,
            ServiceKind::CloudSaves => self.cloud_saves_enabled,
            ServiceKind::Ads => self.ads_enabled,
            ServiceKind::Iap => self.iap_enabled,
        }
    }

    pub fn backend(&self, kind: ServiceKind) -> &BackendKind {
        match kind {
            ServiceKind::Achievements => &self.achievements_backend,
            ServiceKind::Leaderboards => &self.leaderboards_backend,
            ServiceKind::CloudSaves => &self.cloud_saves_backend,
            ServiceKind::Ads => &self.ads_backend,
            ServiceKind::Iap => &self.iap_backend,
        }
    }

    /// Explicit opt-in for ONE service with the mock Steam backend.
    /// Other services stay exactly as they were (still off).
    pub fn enable_mock_steam(&mut self, kind: ServiceKind) {
        self.enable_mock(kind, MockBackend::steam(), BackendKind::MockSteam);
    }

    /// Explicit opt-in for ONE service with the mock itch backend.
    pub fn enable_mock_itch(&mut self, kind: ServiceKind) {
        self.enable_mock(kind, MockBackend::itch(), BackendKind::MockItch);
    }

    fn enable_mock(&mut self, kind: ServiceKind, mock: MockBackend, backend: BackendKind) {
        // One MockBackend serves all five traits; each service gets
        // its own instance so enabling achievements cannot leak
        // state into leaderboards/cloud saves.
        match kind {
            ServiceKind::Achievements => {
                self.achievements = Some(Box::new(MockBackend {
                    name: mock.name.clone(),
                    ..Default::default()
                }));
                self.achievements_enabled = true;
                self.achievements_backend = backend;
            }
            ServiceKind::Leaderboards => {
                self.leaderboards = Some(Box::new(MockBackend {
                    name: mock.name.clone(),
                    ..Default::default()
                }));
                self.leaderboards_enabled = true;
                self.leaderboards_backend = backend;
            }
            ServiceKind::CloudSaves => {
                self.cloud_saves = Some(Box::new(MockBackend {
                    name: mock.name.clone(),
                    ..Default::default()
                }));
                self.cloud_saves_enabled = true;
                self.cloud_saves_backend = backend;
            }
            ServiceKind::Ads => {
                self.ads = Some(Box::new(MockBackend {
                    name: mock.name.clone(),
                    ..Default::default()
                }));
                self.ads_enabled = true;
                self.ads_backend = backend;
            }
            ServiceKind::Iap => {
                self.iap = Some(Box::new(MockBackend {
                    name: mock.name.clone(),
                    ..Default::default()
                }));
                self.iap_enabled = true;
                self.iap_backend = backend;
            }
        }
    }

    /// Opt a service back out: backend dropped, calls go no-op /
    /// NotConfigured again. The mock's in-memory state is discarded.
    pub fn disable(&mut self, kind: ServiceKind) {
        match kind {
            ServiceKind::Achievements => {
                self.achievements = None;
                self.achievements_enabled = false;
                self.achievements_backend = BackendKind::None;
            }
            ServiceKind::Leaderboards => {
                self.leaderboards = None;
                self.leaderboards_enabled = false;
                self.leaderboards_backend = BackendKind::None;
            }
            ServiceKind::CloudSaves => {
                self.cloud_saves = None;
                self.cloud_saves_enabled = false;
                self.cloud_saves_backend = BackendKind::None;
            }
            ServiceKind::Ads => {
                self.ads = None;
                self.ads_enabled = false;
                self.ads_backend = BackendKind::None;
            }
            ServiceKind::Iap => {
                self.iap = None;
                self.iap_enabled = false;
                self.iap_backend = BackendKind::None;
            }
        }
    }

    // -- Service entry points (games/editor call these, never the
    //    trait objects directly) --

    pub fn unlock_achievement(&mut self, id: &str) -> ServiceResult<bool> {
        match &mut self.achievements {
            Some(b) if self.achievements_enabled => b.unlock(id),
            _ => Ok(false), // disabled: no-op, never a network call
        }
    }

    pub fn is_achievement_unlocked(&self, id: &str) -> bool {
        match &self.achievements {
            Some(b) if self.achievements_enabled => b.is_unlocked(id),
            _ => false,
        }
    }

    pub fn submit_score(&mut self, board: &str, player: &str, score: i64) -> ServiceResult<()> {
        match &mut self.leaderboards {
            Some(b) if self.leaderboards_enabled => b.submit_score(board, player, score),
            _ => Ok(()), // disabled: no-op, score discarded
        }
    }

    pub fn top_scores(&self, board: &str, limit: usize) -> Vec<(String, i64)> {
        match &self.leaderboards {
            Some(b) if self.leaderboards_enabled => b.top_scores(board, limit),
            _ => Vec::new(),
        }
    }

    pub fn cloud_save(&mut self, slot: &str, data: &[u8]) -> ServiceResult<()> {
        match &mut self.cloud_saves {
            Some(b) if self.cloud_saves_enabled => b.save(slot, data),
            _ => Err(ServiceError::NotConfigured("cloud_saves".to_string())),
        }
    }

    pub fn cloud_load(&self, slot: &str) -> ServiceResult<Option<Vec<u8>>> {
        match &self.cloud_saves {
            Some(b) if self.cloud_saves_enabled => b.load(slot),
            _ => Err(ServiceError::NotConfigured("cloud_saves".to_string())),
        }
    }

    pub fn cloud_delete(&mut self, slot: &str) -> ServiceResult<()> {
        match &mut self.cloud_saves {
            Some(b) if self.cloud_saves_enabled => b.delete(slot),
            _ => Err(ServiceError::NotConfigured("cloud_saves".to_string())),
        }
    }

    pub fn show_ad(&mut self, placement: &str) -> ServiceResult<AdResult> {
        match &mut self.ads {
            Some(b) if self.ads_enabled => b.show_ad(placement),
            _ => Err(ServiceError::NotConfigured("ads".to_string())),
        }
    }

    pub fn purchase(&mut self, product_id: &str) -> ServiceResult<PurchaseResult> {
        match &mut self.iap {
            Some(b) if self.iap_enabled => b.purchase(product_id),
            _ => Err(ServiceError::NotConfigured("iap".to_string())),
        }
    }

    pub fn owns_product(&self, product_id: &str) -> bool {
        match &self.iap {
            Some(b) if self.iap_enabled => b.owns(product_id),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_services_disabled_by_default() {
        let reg = ServiceRegistry::new();
        for kind in ServiceKind::all() {
            assert!(!reg.is_enabled(*kind), "{kind:?} must be OFF by default");
            assert_eq!(*reg.backend(*kind), BackendKind::None);
        }
    }

    #[test]
    fn disabled_calls_are_noops_and_never_error_for_achievements_leaderboards() {
        let mut reg = ServiceRegistry::new();
        // Achievements / leaderboards: no-op Ok, nothing recorded.
        assert_eq!(reg.unlock_achievement("first-win").unwrap(), false);
        assert!(!reg.is_achievement_unlocked("first-win"));
        reg.submit_score("highscores", "player1", 999).unwrap();
        assert!(reg.top_scores("highscores", 10).is_empty());
    }

    #[test]
    fn disabled_cloud_ads_iap_return_not_configured() {
        let mut reg = ServiceRegistry::new();
        assert_eq!(
            reg.cloud_save("slot1", b"data"),
            Err(ServiceError::NotConfigured("cloud_saves".to_string()))
        );
        assert_eq!(
            reg.cloud_load("slot1"),
            Err(ServiceError::NotConfigured("cloud_saves".to_string()))
        );
        assert_eq!(
            reg.show_ad("banner"),
            Err(ServiceError::NotConfigured("ads".to_string()))
        );
        assert_eq!(
            reg.purchase("gold-pack"),
            Err(ServiceError::NotConfigured("iap".to_string()))
        );
        assert!(!reg.owns_product("gold-pack"));
    }

    #[test]
    fn enabling_mock_steam_records_achievement_and_leaderboard_score() {
        let mut reg = ServiceRegistry::new();
        reg.enable_mock_steam(ServiceKind::Achievements);
        reg.enable_mock_steam(ServiceKind::Leaderboards);
        assert!(reg.unlock_achievement("first-win").unwrap());
        assert!(reg.is_achievement_unlocked("first-win"));
        assert!(
            !reg.unlock_achievement("first-win").unwrap(),
            "second unlock is not new"
        );
        reg.submit_score("highscores", "alice", 500).unwrap();
        reg.submit_score("highscores", "bob", 900).unwrap();
        reg.submit_score("highscores", "carol", 700).unwrap();
        assert_eq!(
            reg.top_scores("highscores", 2),
            vec![("bob".to_string(), 900), ("carol".to_string(), 700)]
        );
        // itch mock behaves the same (in-memory, no network).
        let mut itch = ServiceRegistry::new();
        itch.enable_mock_itch(ServiceKind::Achievements);
        assert!(itch.unlock_achievement("first-win").unwrap());
    }

    #[test]
    fn cloud_save_round_trips_through_mock() {
        let mut reg = ServiceRegistry::new();
        reg.enable_mock_steam(ServiceKind::CloudSaves);
        assert_eq!(
            reg.cloud_load("slot1").unwrap(),
            None,
            "missing slot is None, not an error"
        );
        reg.cloud_save("slot1", b"save-bytes-123").unwrap();
        assert_eq!(
            reg.cloud_load("slot1").unwrap(),
            Some(b"save-bytes-123".to_vec())
        );
        reg.cloud_save("slot1", b"updated").unwrap();
        assert_eq!(reg.cloud_load("slot1").unwrap(), Some(b"updated".to_vec()));
        reg.cloud_delete("slot1").unwrap();
        assert_eq!(reg.cloud_load("slot1").unwrap(), None);
    }

    #[test]
    fn ads_and_iap_work_only_after_a_backend_is_registered() {
        let mut reg = ServiceRegistry::new();
        reg.enable_mock_steam(ServiceKind::Ads);
        assert_eq!(reg.show_ad("banner").unwrap(), AdResult::Shown);
        // IAP still not configured — enabling ads did not enable IAP.
        assert_eq!(
            reg.purchase("gold-pack"),
            Err(ServiceError::NotConfigured("iap".to_string()))
        );
        reg.enable_mock_itch(ServiceKind::Iap);
        assert_eq!(
            reg.purchase("gold-pack").unwrap(),
            PurchaseResult::Purchased
        );
        assert!(reg.owns_product("gold-pack"));
        assert_eq!(
            reg.purchase("gold-pack").unwrap(),
            PurchaseResult::AlreadyOwned
        );
    }

    #[test]
    fn enabling_one_service_does_not_enable_others() {
        let mut reg = ServiceRegistry::new();
        reg.enable_mock_steam(ServiceKind::Achievements);
        assert!(reg.is_enabled(ServiceKind::Achievements));
        for kind in [
            ServiceKind::Leaderboards,
            ServiceKind::CloudSaves,
            ServiceKind::Ads,
            ServiceKind::Iap,
        ] {
            assert!(!reg.is_enabled(kind), "{kind:?} must stay off");
        }
        // The still-disabled services stay no-op / not-configured.
        reg.submit_score("b", "p", 1).unwrap();
        assert!(reg.top_scores("b", 5).is_empty());
        assert!(reg.cloud_load("s").is_err());
        assert!(reg.show_ad("x").is_err());
    }

    #[test]
    fn disable_returns_service_to_noop() {
        let mut reg = ServiceRegistry::new();
        reg.enable_mock_steam(ServiceKind::Achievements);
        assert!(reg.unlock_achievement("a").unwrap());
        reg.disable(ServiceKind::Achievements);
        assert!(!reg.is_enabled(ServiceKind::Achievements));
        assert!(
            !reg.is_achievement_unlocked("a"),
            "mock state is discarded on disable"
        );
        assert_eq!(reg.unlock_achievement("a").unwrap(), false);
    }

    #[test]
    fn disabled_trait_implementations_behave_as_noops() {
        let mut a = DisabledAchievements;
        assert_eq!(a.unlock("x").unwrap(), false);
        assert!(!a.is_unlocked("x"));
        assert!(a.unlocked_ids().is_empty());
        let mut c = DisabledCloudSaves;
        assert!(c.save("s", b"x").is_err());
        assert!(c.load("s").is_err());
        let mut ads = DisabledAds;
        assert!(ads.show_ad("b").is_err());
        let mut iap = DisabledIap;
        assert!(iap.purchase("p").is_err());
        assert!(!iap.owns("p"));
    }

    #[test]
    fn mock_backend_traits_directly() {
        let mut m = MockBackend::steam();
        assert!(m.unlock("win").unwrap());
        assert_eq!(m.unlocked_ids(), vec!["win".to_string()]);
        m.submit_score("board", "zoe", 42).unwrap();
        assert_eq!(m.top_scores("board", 5), vec![("zoe".to_string(), 42)]);
        m.save("slot", b"hi").unwrap();
        assert_eq!(m.load("slot").unwrap(), Some(b"hi".to_vec()));
        assert_eq!(m.list_slots(), vec!["slot".to_string()]);
        assert_eq!(m.purchase("dlc").unwrap(), PurchaseResult::Purchased);
        assert!(m.owns("dlc"));
    }
}
