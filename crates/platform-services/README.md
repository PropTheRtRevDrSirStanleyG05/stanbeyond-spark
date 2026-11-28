# platform-services — Platform Services + Monetization as Optional Plugins (Round 5, item 45)

Steam/itch achievements, leaderboards, cloud saves, ads, IAP
hooks — as a plugin interface with an explicit per-service opt-in.

## OFF BY DEFAULT — binding rule (Stanley 2026-11-27)

**Every service is DISABLED unless the user explicitly opts in,
per service** (editor checkboxes, or the exported game's
settings). While disabled:

- Achievements / leaderboards: calls are **no-ops** — `unlock`
  returns `Ok(false)`, `submit_score` returns `Ok(())` and the
  score is discarded, `top_scores` is empty.
- Cloud saves / ads / IAP: calls return
  `ServiceError::NotConfigured("<service>")`.

**Nothing in this crate ever reaches a network.** There is no
real Steam/itch/ads network code anywhere here: the only backends
shipped are in-memory mocks for tests. A real backend is a future
plugin implementing the traits below; until one is registered,
nothing leaves the machine. **NEVER call a real Steam/itch/ads
network in v0.1.**

## Model

- Traits (one per service): `Achievements`, `Leaderboards`,
  `CloudSaves`, `Ads`, `Iap`. Each has a disabled/no-op
  implementation as the DEFAULT (`DisabledAchievements`,
  `DisabledLeaderboards`, `DisabledCloudSaves`, `DisabledAds`,
  `DisabledIap`).
- `MockBackend` (`MockBackend::steam()` / `::itch()`): in-memory
  achievements + leaderboards + cloud saves + owned products.
  Implements all five traits. No network, ever.
- `ServiceRegistry`: the entry point games/editor call.
  - `ServiceRegistry::new()` — all services OFF, no backends.
  - `enable_mock_steam(kind)` / `enable_mock_itch(kind)` —
    explicit opt-in for ONE service. Other services stay off.
    Each service gets its own mock instance, so enabling
    achievements cannot leak state into leaderboards/cloud saves.
  - `disable(kind)` — opts back out; the mock's in-memory state
    is discarded and calls go no-op / `NotConfigured` again.
  - `is_enabled(kind)` / `backend(kind)` — for the settings UI.
  - Entry points: `unlock_achievement`,
    `is_achievement_unlocked`, `submit_score`, `top_scores`,
    `cloud_save`, `cloud_load`, `cloud_delete`, `show_ad`,
    `purchase`, `owns_product`.

## Tests (10)

All services disabled by default (every `ServiceKind`, backend
`None`); disabled achievement/leaderboard calls are no-ops;
disabled cloud/ads/IAP return `NotConfigured`; enabling the
mock Steam backend records an achievement (second unlock is
not new) + leaderboard scores in best-first order (itch mock
same); cloud save round-trips through the mock (missing slot is
`Ok(None)`, overwrite, delete); ads work only after a backend
is registered while IAP stays `NotConfigured` until it too is
enabled; enabling one service does not enable the others;
`disable` returns a service to no-op and discards mock state;
the `Disabled*` trait implementations behave as no-ops
directly; `MockBackend` traits directly.

## Seam — editor / shell worker (NOT built here)

| UI element | Crate API |
|---|---|
| Per-service enable checkbox (default OFF) | `enable_mock_steam(kind)` / `enable_mock_itch(kind)` on tick; `disable(kind)` on untick |
| Backend dropdown per service (Steam / itch) | `BackendKind::MockSteam` / `MockItch` — in v0.1 both are the in-memory mock; a real backend is a future plugin |
| Settings display | `is_enabled(kind)` / `backend(kind)` |
| Game code (achievements, scores, saves, ads, IAP) | The `ServiceRegistry` entry points above — never the trait objects directly |
| Real Steam/itch backend (future) | Implement the five traits against the real SDK, register it in place of the mock. Do NOT add network code to this crate's default path; the off-by-default rule must survive the swap |

## Honest gaps

- **No real platform backend exists in v0.1.** The mocks prove
  the interface + gating, not Steamworks/itch integration.
  Shipping a real backend needs the Steamworks SDK (proprietary
  licence — record it when it lands) and/or itch's API, plus
  per-platform build/packaging work. Nothing here should be
  read as "Steam achievements work".
- Ads in the mock return `Shown` without showing anything —
  there is no ad SDK, no placement, no revenue.
- IAP in the mock records ownership in memory only; nothing is
  charged, nothing persists across runs.
- Cloud saves in the mock are in-memory only; a real backend
  must persist to the platform's cloud and handle conflicts
  (last-write-wins vs merge is undecided).
- The registry holds one backend per service; a game wanting
  Steam achievements + itch leaderboards at once can do that
  (per-service backends), but two backends for the SAME service
  is not modelled.
