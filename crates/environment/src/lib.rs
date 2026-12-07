//! STANBEYOND Spark — environment crate (launch-competitiveness
//! item 30)
//!
//! Procedural sky, ocean and weather as pure math over plain numbers:
//!
//! * [`sky_colors`] — time-of-day + cloud coverage -> zenith / horizon
//!   / sun colours and sun direction.
//! * [`ocean_height_at`] — animated wave height at `(x, z, t)`.
//! * [`Weather`] — rain / snow / fog (dropdown enums) with intensity;
//!   [`particle_count`] and [`fog_density`] derive counts/density.
//!
//! No GPU, no assets, no randomness: the same inputs always give the
//! same outputs, so the editor preview and the game agree. The
//! renderer samples these per frame (sky gradient, ocean mesh
//! displacement, weather particles); see `README.md` for the seam.

use serde::{Deserialize, Serialize};

/// RGB colour, components 0..1.
pub type Rgb = [f32; 3];

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
    ]
}

fn clamp01(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

// ----------------------------------------------------------------- sky

/// Sky parameters — all dropdown/slider values in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SkyParams {
    /// Time of day in hours, 0..24 (0 = midnight, 12 = noon).
    pub time_of_day_hours: f32,
    /// Cloud coverage 0..1 (0 = clear, 1 = overcast).
    pub cloud_coverage: f32,
    /// Atmospheric haze 0..1 (0 = crisp, 1 = hazy). Default 0.25.
    #[serde(default = "default_turbidity")]
    pub turbidity: f32,
}

fn default_turbidity() -> f32 {
    0.25
}

impl Default for SkyParams {
    fn default() -> Self {
        Self {
            time_of_day_hours: 12.0,
            cloud_coverage: 0.0,
            turbidity: 0.25,
        }
    }
}

impl SkyParams {
    /// Sun elevation above the horizon, -90..90 degrees. Negative at
    /// night. Model: sine over the day, peaking at noon (60 deg),
    /// trough at midnight (-60 deg).
    pub fn sun_elevation_deg(&self) -> f32 {
        let hours = if self.time_of_day_hours.is_finite() {
            self.time_of_day_hours.rem_euclid(24.0)
        } else {
            12.0
        };
        let t = (hours / 24.0) * std::f32::consts::TAU;
        // sin peaks at 6h with this phase; shift so it peaks at 12h.
        (60.0 * (t - std::f32::consts::FRAC_PI_2).sin())
            .max(-90.0)
            .min(90.0)
    }

    /// Sun azimuth in degrees (0 = east at sunrise, 180 = west at
    /// sunset), sweeping 0..360 across the day.
    pub fn sun_azimuth_deg(&self) -> f32 {
        let hours = if self.time_of_day_hours.is_finite() {
            self.time_of_day_hours.rem_euclid(24.0)
        } else {
            12.0
        };
        (hours / 24.0 * 360.0 - 90.0).rem_euclid(360.0)
    }

    /// Unit sun direction (points from the scene toward the sun).
    pub fn sun_direction(&self) -> [f32; 3] {
        let el = self.sun_elevation_deg().to_radians();
        let az = self.sun_azimuth_deg().to_radians();
        [el.cos() * az.cos(), el.sin(), el.cos() * az.sin()]
    }

    /// True while the sun is above the horizon.
    pub fn is_daytime(&self) -> bool {
        self.sun_elevation_deg() > 0.0
    }
}

/// Colours the renderer needs for one frame of sky.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SkyColors {
    /// Colour straight overhead.
    pub zenith: Rgb,
    /// Colour at the horizon.
    pub horizon: Rgb,
    /// Colour of the sun disc / glow.
    pub sun_color: Rgb,
    /// Overall daylight factor 0..1 (0 = night, 1 = noon).
    pub daylight: f32,
}

/// Compute sky colours from [`SkyParams`]. Deterministic; colours
/// interpolate between night / dawn / day / dusk keyframes by sun
/// elevation, then clouds grey the sky toward overcast and haze
/// lifts the horizon.
pub fn sky_colors(params: SkyParams) -> SkyColors {
    let el = params.sun_elevation_deg();
    let clouds = clamp01(params.cloud_coverage);
    let haze = clamp01(params.turbidity);

    // Keyframes keyed by elevation (deg): night, dawn, day.
    const NIGHT_ZENITH: Rgb = [0.012, 0.016, 0.05];
    const NIGHT_HORIZON: Rgb = [0.03, 0.04, 0.09];
    const DAWN_ZENITH: Rgb = [0.16, 0.20, 0.42];
    const DAWN_HORIZON: Rgb = [0.98, 0.45, 0.20];
    const DAY_ZENITH: Rgb = [0.20, 0.45, 0.85];
    const DAY_HORIZON: Rgb = [0.65, 0.80, 0.95];
    const NIGHT_SUN: Rgb = [0.10, 0.12, 0.20];
    const DAWN_SUN: Rgb = [1.0, 0.55, 0.25];
    const DAY_SUN: Rgb = [1.0, 0.95, 0.80];

    // Blend factor day: 0 at/below horizon, 1 at 30 deg and above.
    let day_t = clamp01(el / 30.0);
    // Dawn band: peaks at the horizon, fades by 15 deg either way.
    let dawn_t = clamp01(1.0 - (el.abs() / 15.0));

    let mut zenith = lerp_rgb(NIGHT_ZENITH, DAY_ZENITH, day_t);
    zenith = lerp_rgb(zenith, DAWN_ZENITH, dawn_t * (1.0 - day_t));
    let mut horizon = lerp_rgb(NIGHT_HORIZON, DAY_HORIZON, day_t);
    horizon = lerp_rgb(horizon, DAWN_HORIZON, dawn_t * (1.0 - day_t));
    let mut sun = lerp_rgb(NIGHT_SUN, DAY_SUN, day_t);
    sun = lerp_rgb(sun, DAWN_SUN, dawn_t * (1.0 - day_t));

    // Clouds: grey the sky toward flat overcast grey, more at the
    // horizon; sun dims with cloud cover.
    const OVERCAST: Rgb = [0.55, 0.57, 0.60];
    zenith = lerp_rgb(zenith, OVERCAST, clouds * 0.7);
    horizon = lerp_rgb(horizon, OVERCAST, clouds * 0.85);
    sun = lerp_rgb(sun, [0.7, 0.7, 0.72], clouds * 0.8);

    // Haze lifts the horizon toward white.
    horizon = lerp_rgb(horizon, [0.9, 0.92, 0.95], haze * 0.4);

    SkyColors {
        zenith,
        horizon,
        sun_color: sun,
        daylight: day_t,
    }
}

// --------------------------------------------------------------- ocean

/// Ocean parameters — sliders in the editor.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OceanParams {
    /// Wave height (amplitude of the largest wave) in metres.
    pub wave_height: f32,
    /// Wavelength of the largest wave in metres.
    pub wave_length: f32,
    /// Wave travel speed in m/s.
    pub wave_speed: f32,
    /// Size of the ocean plane in metres (square, centred on origin).
    pub plane_size: f32,
}

impl Default for OceanParams {
    fn default() -> Self {
        Self {
            wave_height: 0.5,
            wave_length: 12.0,
            wave_speed: 1.5,
            plane_size: 200.0,
        }
    }
}

impl OceanParams {
    /// Hard bound: `|height| <= wave_height * 1.75` (sum of the three
    /// wave amplitudes: 1.0 + 0.5 + 0.25).
    pub fn max_height(&self) -> f32 {
        self.wave_height.max(0.0) * 1.75
    }
}

/// Animated ocean height at `(x, z, t)`: three directional sine
/// waves (amplitudes 1.0 / 0.5 / 0.25 of `wave_height`, wavelengths
/// 1.0 / 0.5 / 0.25 of `wave_length`). Deterministic and bounded —
/// see [`OceanParams::max_height`]. The renderer displaces its ocean
/// mesh with this function.
pub fn ocean_height_at(x: f32, z: f32, t: f32, params: OceanParams) -> f32 {
    let h = params.wave_height.max(0.0);
    let l = params.wave_length.max(0.1);
    let s = params.wave_speed;
    let k = std::f32::consts::TAU / l; // wave number of the main wave
                                       // Directions: mostly +x, diagonal, mostly +z — fixed, so the
                                       // pattern is stable and the function stays deterministic.
    let w1 = (k * (x * 0.8 + z * 0.6) - k * s * t).sin();
    let w2 = (2.0 * k * (x * 0.3 - z * 0.95) - 1.6 * k * s * t).sin();
    let w3 = (4.0 * k * (x * 0.9 + z * 0.44) - 2.8 * k * s * t).sin();
    let height = h * (w1 + 0.5 * w2 + 0.25 * w3);
    // Finite inputs can still overflow while constructing wave phases,
    // making `sin(infinity)` NaN. Preserve the documented bounded result.
    if height.is_finite() {
        height
    } else {
        0.0
    }
}

// -------------------------------------------------------------- weather

/// Weather type (dropdown). `Clear` is the off state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeatherKind {
    Clear,
    Rain,
    Snow,
    Fog,
    /// Rain + fog + wind together.
    Storm,
}

impl WeatherKind {
    pub fn dropdown_options() -> &'static [&'static str] {
        &["Clear", "Rain", "Snow", "Fog", "Storm"]
    }
}

/// One weather setting: kind + intensity 0..1 (slider).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Weather {
    pub kind: WeatherKind,
    /// 0 = off, 1 = heaviest.
    pub intensity: f32,
}

impl Default for Weather {
    fn default() -> Self {
        Self {
            kind: WeatherKind::Clear,
            intensity: 0.0,
        }
    }
}

impl Weather {
    pub fn intensity_clamped(&self) -> f32 {
        if self.kind == WeatherKind::Clear {
            0.0
        } else {
            clamp01(self.intensity)
        }
    }
}

/// Particle count the renderer should spawn for this weather over a
/// `area_m2` patch of sky (rain drops / snowflakes). Scales linearly
/// with intensity: rain 0..4000, snow 0..2500, storm 0..6000 per
/// 10,000 m². Fog and Clear spawn no particles.
pub fn particle_count(weather: Weather, area_m2: f32) -> u32 {
    let per_10k = match weather.kind {
        WeatherKind::Rain => 4000.0,
        WeatherKind::Snow => 2500.0,
        WeatherKind::Storm => 6000.0,
        WeatherKind::Fog | WeatherKind::Clear => 0.0,
    };
    (per_10k * weather.intensity_clamped() * (area_m2 / 10_000.0).max(0.0)) as u32
}

/// Fog density (exponential fog factor) 0..1. Rain adds a little fog,
/// Fog and Storm add a lot; Clear/Snow add none by themselves.
pub fn fog_density(weather: Weather) -> f32 {
    let i = weather.intensity_clamped();
    match weather.kind {
        WeatherKind::Fog => 0.10 * i,
        WeatherKind::Storm => 0.05 * i,
        WeatherKind::Rain => 0.005 * i,
        WeatherKind::Snow => 0.002 * i,
        WeatherKind::Clear => 0.0,
    }
}

/// A full environment preset for the editor: sky + ocean + weather
/// together (e.g. "Sunny Day", "Stormy Night").
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentPreset {
    pub name: String,
    pub sky: SkyParams,
    pub ocean: OceanParams,
    pub weather: Weather,
}

impl EnvironmentPreset {
    pub fn sunny_day() -> Self {
        Self {
            name: "Sunny Day".into(),
            sky: SkyParams {
                time_of_day_hours: 12.0,
                cloud_coverage: 0.1,
                turbidity: 0.2,
            },
            ocean: OceanParams::default(),
            weather: Weather::default(),
        }
    }

    pub fn stormy_night() -> Self {
        Self {
            name: "Stormy Night".into(),
            sky: SkyParams {
                time_of_day_hours: 23.0,
                cloud_coverage: 0.9,
                turbidity: 0.5,
            },
            ocean: OceanParams {
                wave_height: 1.8,
                wave_length: 20.0,
                wave_speed: 3.0,
                plane_size: 200.0,
            },
            weather: Weather {
                kind: WeatherKind::Storm,
                intensity: 0.8,
            },
        }
    }

    pub fn preset_names() -> &'static [&'static str] {
        &["Sunny Day", "Stormy Night"]
    }
}

// ------------------------------------------------------- play-loop state

/// One frame of environment values, as the renderer consumes them.
/// Produced by [`EnvironmentState::step`]; pure functions
/// ([`sky_colors`], [`fog_density`], [`particle_count`]) stay the
/// single source of truth for the values themselves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentFrame {
    /// Sky colours for the current time of day.
    pub sky: SkyColors,
    /// Unit sun direction (points from the scene toward the sun).
    pub sun_direction: [f32; 3],
    /// Overall daylight factor 0..1 (0 = night, 1 = noon).
    pub daylight: f32,
    /// Exponential fog factor 0..1 for the current weather.
    pub fog_density: f32,
    /// Weather particles (rain drops / snowflakes) over
    /// [`EnvironmentState::weather_area_m2`].
    pub weather_particle_count: u32,
    /// Accumulated seconds; feed to [`ocean_height_at`] as `t`.
    pub ocean_time: f32,
}

/// Stateful play-loop clock for the environment: advances time of day
/// and ocean time once per tick. The play loop calls [`step`](Self::step)
/// every tick and hands the returned frame to the renderer; nothing
/// here touches the GPU. `day_length_secs` of 0 freezes time of day
/// (the editor preview default); 240 s gives a four-minute day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentState {
    pub sky: SkyParams,
    pub weather: Weather,
    pub ocean: OceanParams,
    /// Real seconds for one full 24 h day; 0.0 = time of day frozen.
    pub day_length_secs: f32,
    /// Accumulated seconds fed to [`ocean_height_at`] as `t`.
    pub ocean_time: f32,
    /// Sky area in m² the weather particle count is computed over.
    pub weather_area_m2: f32,
}

impl EnvironmentState {
    /// State from a preset, with a frozen time of day (the preset's
    /// own hour) and the default day length.
    pub fn from_preset(preset: EnvironmentPreset) -> Self {
        Self {
            sky: preset.sky,
            weather: preset.weather,
            ocean: preset.ocean,
            day_length_secs: 240.0,
            ocean_time: 0.0,
            weather_area_m2: 10_000.0,
        }
    }

    /// Advance by `dt` seconds of game time and return this frame's
    /// environment values. Invalid `dt` (non-finite / negative)
    /// advances nothing but still returns the current frame.
    pub fn step(&mut self, dt: f32) -> EnvironmentFrame {
        let dt = if dt.is_finite() && dt >= 0.0 { dt } else { 0.0 };
        let next_ocean_time = f64::from(self.ocean_time) + f64::from(dt);
        if next_ocean_time.is_finite() && next_ocean_time <= f64::from(f32::MAX) {
            self.ocean_time = next_ocean_time as f32;
        }
        if self.day_length_secs.is_finite() && self.day_length_secs > 0.0 {
            let advance_hours =
                (f64::from(dt) * 24.0 / f64::from(self.day_length_secs)).rem_euclid(24.0);
            let current_hours = if self.sky.time_of_day_hours.is_finite() {
                f64::from(self.sky.time_of_day_hours)
            } else {
                0.0
            };
            self.sky.time_of_day_hours = (current_hours + advance_hours).rem_euclid(24.0) as f32;
        }
        let sky = sky_colors(self.sky);
        EnvironmentFrame {
            sky,
            sun_direction: self.sky.sun_direction(),
            daylight: sky.daylight,
            fog_density: fog_density(self.weather),
            weather_particle_count: particle_count(self.weather, self.weather_area_m2),
            ocean_time: self.ocean_time,
        }
    }

    /// Swap the weather (e.g. from a quest / dialogue cue).
    pub fn set_weather(&mut self, weather: Weather) {
        self.weather = weather;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brightness(c: Rgb) -> f32 {
        (c[0] + c[1] + c[2]) / 3.0
    }

    #[test]
    fn sky_colours_change_with_time_of_day() {
        let noon = sky_colors(SkyParams {
            time_of_day_hours: 12.0,
            ..Default::default()
        });
        let midnight = sky_colors(SkyParams {
            time_of_day_hours: 0.0,
            ..Default::default()
        });
        let sunset = sky_colors(SkyParams {
            time_of_day_hours: 18.0,
            ..Default::default()
        });
        // Noon is bright and blue; midnight is dark.
        assert!(
            brightness(noon.zenith) > 0.4,
            "noon zenith {:?}",
            noon.zenith
        );
        assert!(
            brightness(midnight.zenith) < 0.05,
            "midnight zenith {:?}",
            midnight.zenith
        );
        assert!((noon.daylight - 1.0).abs() < 1e-6);
        assert!((midnight.daylight - 0.0).abs() < 1e-6);
        // Sunset horizon is red-dominated (dawn/dusk keyframe).
        assert!(
            sunset.horizon[0] > sunset.horizon[2],
            "sunset horizon should be red, got {:?}",
            sunset.horizon
        );
        assert!(sunset.horizon[0] > 0.5);
        // Sunrise mirrors sunset.
        let sunrise = sky_colors(SkyParams {
            time_of_day_hours: 6.0,
            ..Default::default()
        });
        assert!(sunrise.horizon[0] > sunrise.horizon[2]);
        // Sun elevation: noon high, midnight low, sunrise/sunset ~0.
        assert!(
            SkyParams {
                time_of_day_hours: 12.0,
                ..Default::default()
            }
            .sun_elevation_deg()
                > 50.0
        );
        assert!(
            SkyParams {
                time_of_day_hours: 0.0,
                ..Default::default()
            }
            .sun_elevation_deg()
                < -50.0
        );
        let el6 = SkyParams {
            time_of_day_hours: 6.0,
            ..Default::default()
        }
        .sun_elevation_deg();
        assert!(el6.abs() < 1.0, "sunrise elevation {el6}");
        // Daytime flag follows the sun.
        assert!(SkyParams {
            time_of_day_hours: 12.0,
            ..Default::default()
        }
        .is_daytime());
        assert!(!SkyParams {
            time_of_day_hours: 0.0,
            ..Default::default()
        }
        .is_daytime());
    }

    #[test]
    fn extreme_finite_steps_do_not_poison_environment_clocks() {
        let mut state = EnvironmentState::from_preset(EnvironmentPreset::sunny_day());
        state.day_length_secs = f32::from_bits(1);

        let first = state.step(f32::MAX);
        assert!(first.ocean_time.is_finite());
        assert_eq!(state.ocean_time, f32::MAX);
        assert!(state.sky.time_of_day_hours.is_finite());
        assert!((0.0..24.0).contains(&state.sky.time_of_day_hours));

        let second = state.step(f32::MAX);
        assert!(second.ocean_time.is_finite());
        assert_eq!(
            state.ocean_time,
            f32::MAX,
            "overflowing ocean time is skipped"
        );
        assert!(state.sky.time_of_day_hours.is_finite());
        assert!((0.0..24.0).contains(&state.sky.time_of_day_hours));

        state.day_length_secs = 240.0;
        state.step(10.0);
        assert!(state.sky.time_of_day_hours.is_finite());
        assert!((0.0..24.0).contains(&state.sky.time_of_day_hours));
    }

    #[test]
    fn clouds_grey_the_sky() {
        let clear = sky_colors(SkyParams {
            time_of_day_hours: 12.0,
            cloud_coverage: 0.0,
            turbidity: 0.0,
        });
        let overcast = sky_colors(SkyParams {
            time_of_day_hours: 12.0,
            cloud_coverage: 1.0,
            turbidity: 0.0,
        });
        // Overcast zenith is greyer: R/G/B closer together than clear blue.
        let spread = |c: Rgb| {
            c.iter().fold(0.0f32, |m, v| m.max(*v)) - c.iter().fold(1.0f32, |m, v| m.min(*v))
        };
        assert!(spread(overcast.zenith) < spread(clear.zenith));
        assert!(brightness(overcast.sun_color) < brightness(clear.sun_color));
    }

    #[test]
    fn ocean_height_is_deterministic_and_bounded() {
        let p = OceanParams::default();
        let a = ocean_height_at(3.0, -7.0, 1.25, p);
        let b = ocean_height_at(3.0, -7.0, 1.25, p);
        assert_eq!(a, b, "same inputs must give the same height");
        // Sweep a grid over space and time: nothing may exceed the bound.
        let max = p.max_height();
        for i in 0..50 {
            for j in 0..50 {
                let t = (i as f32) * 0.37;
                let h = ocean_height_at(i as f32 * 1.3, j as f32 * 0.9, t, p);
                assert!(h.abs() <= max + 1e-5, "height {h} exceeded bound {max}");
            }
        }
        // The sea actually moves: height changes with time and place.
        assert_ne!(
            ocean_height_at(0.0, 0.0, 0.0, p),
            ocean_height_at(0.0, 0.0, 2.0, p)
        );
        assert_ne!(
            ocean_height_at(0.0, 0.0, 0.0, p),
            ocean_height_at(5.0, 0.0, 0.0, p)
        );
        // Calm sea (zero height) is flat.
        let calm = OceanParams {
            wave_height: 0.0,
            ..OceanParams::default()
        };
        assert_eq!(ocean_height_at(1.0, 2.0, 3.0, calm), 0.0);
    }

    #[test]
    fn ocean_negative_wave_height_has_zero_bound_and_height() {
        let negative = OceanParams {
            wave_height: -1.0,
            ..OceanParams::default()
        };
        let max = negative.max_height();
        let height = ocean_height_at(1.0, 2.0, 3.0, negative);
        assert_eq!(max, 0.0);
        assert_eq!(height, 0.0);
        assert!(height.abs() <= max);
    }

    #[test]
    fn weather_intensity_scales_particle_counts() {
        let rain = |i: f32| {
            particle_count(
                Weather {
                    kind: WeatherKind::Rain,
                    intensity: i,
                },
                10_000.0,
            )
        };
        assert_eq!(rain(0.0), 0);
        assert_eq!(rain(0.5), 2000);
        assert_eq!(rain(1.0), 4000);
        // Snow is lighter than rain at the same intensity.
        assert!(
            particle_count(
                Weather {
                    kind: WeatherKind::Snow,
                    intensity: 1.0
                },
                10_000.0
            ) < rain(1.0)
        );
        // Storm is heaviest.
        assert!(
            particle_count(
                Weather {
                    kind: WeatherKind::Storm,
                    intensity: 1.0
                },
                10_000.0
            ) > rain(1.0)
        );
        // Fog and Clear spawn no particles; counts scale with area.
        assert_eq!(
            particle_count(
                Weather {
                    kind: WeatherKind::Fog,
                    intensity: 1.0
                },
                10_000.0
            ),
            0
        );
        assert_eq!(
            rain(1.0),
            2 * particle_count(
                Weather {
                    kind: WeatherKind::Rain,
                    intensity: 1.0
                },
                5_000.0
            )
        );
        // Clear ignores its intensity value.
        assert_eq!(
            particle_count(
                Weather {
                    kind: WeatherKind::Clear,
                    intensity: 1.0
                },
                10_000.0
            ),
            0
        );
    }

    #[test]
    fn fog_density_follows_kind_and_intensity() {
        assert_eq!(fog_density(Weather::default()), 0.0);
        let fog = |i: f32| {
            fog_density(Weather {
                kind: WeatherKind::Fog,
                intensity: i,
            })
        };
        assert_eq!(fog(0.0), 0.0);
        assert!((fog(1.0) - 0.10).abs() < 1e-6);
        assert!(fog(0.0) < fog(0.5));
        assert!(fog(0.5) < fog(1.0));
        let storm = |i: f32| {
            fog_density(Weather {
                kind: WeatherKind::Storm,
                intensity: i,
            })
        };
        assert_eq!(storm(0.0), 0.0);
        assert!((storm(0.5) - 0.025).abs() < 1e-6);
        assert!((storm(1.0) - 0.05).abs() < 1e-6);
        assert!(
            fog_density(Weather {
                kind: WeatherKind::Fog,
                intensity: 1.0
            }) > fog_density(Weather {
                kind: WeatherKind::Rain,
                intensity: 1.0
            })
        );
    }

    #[test]
    fn environment_preset_serde_round_trips() {
        for preset in [
            EnvironmentPreset::sunny_day(),
            EnvironmentPreset::stormy_night(),
        ] {
            let json = serde_json::to_string(&preset).unwrap();
            let back: EnvironmentPreset = serde_json::from_str(&json).unwrap();
            assert_eq!(back, preset);
        }
        let sky = SkyParams::default();
        let json = serde_json::to_string(&sky).unwrap();
        assert_eq!(serde_json::from_str::<SkyParams>(&json).unwrap(), sky);
        // Sun direction is a unit vector.
        let dir = SkyParams {
            time_of_day_hours: 12.0,
            ..Default::default()
        }
        .sun_direction();
        let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        assert!((len - 1.0).abs() < 1e-6, "sun dir length {len}");
    }

    #[test]
    fn sun_azimuth_matches_sunrise_and_sunset_reference() {
        let azimuth = |hours| {
            SkyParams {
                time_of_day_hours: hours,
                ..Default::default()
            }
            .sun_azimuth_deg()
        };
        assert!(
            azimuth(6.0).abs() < 1e-6,
            "sunrise should be east: {}",
            azimuth(6.0)
        );
        assert!(
            (azimuth(18.0) - 180.0).abs() < 1e-6,
            "sunset should be west"
        );
        assert!((azimuth(0.0) - 270.0).abs() < 1e-6);
        assert!((azimuth(24.0) - 270.0).abs() < 1e-6);
    }

    #[test]
    fn extreme_finite_time_of_day_keeps_sun_direction_finite_and_unit() {
        for hours in [f32::MAX, -f32::MAX, f32::MAX / 2.0, -1.0e30] {
            let params = SkyParams {
                time_of_day_hours: hours,
                ..Default::default()
            };
            assert!(params.sun_azimuth_deg().is_finite(), "hours={hours}");
            let direction = params.sun_direction();
            assert!(
                direction.iter().all(|component| component.is_finite()),
                "hours={hours}, direction={direction:?}"
            );
            let length = direction
                .iter()
                .map(|component| component * component)
                .sum::<f32>()
                .sqrt();
            assert!(
                (length - 1.0).abs() < 1e-5,
                "hours={hours}, length={length}"
            );
        }
    }

    #[test]
    fn sky_colors_sanitize_non_finite_parameters() {
        for params in [
            SkyParams {
                time_of_day_hours: f32::NAN,
                cloud_coverage: f32::NAN,
                turbidity: f32::INFINITY,
            },
            SkyParams {
                time_of_day_hours: f32::NEG_INFINITY,
                cloud_coverage: f32::INFINITY,
                turbidity: f32::NAN,
            },
        ] {
            let colors = sky_colors(params);
            assert!(colors
                .zenith
                .iter()
                .chain(colors.horizon.iter())
                .chain(colors.sun_color.iter())
                .all(|v| v.is_finite()));
            assert!(colors.daylight.is_finite());
            assert!(params.sun_direction().iter().all(|v| v.is_finite()));
        }
    }
}

#[cfg(test)]
mod play_state_tests {
    use super::*;

    #[test]
    fn step_advances_time_of_day_and_ocean_clock() {
        let mut state = EnvironmentState::from_preset(EnvironmentPreset::sunny_day());
        assert!((state.sky.time_of_day_hours - 12.0).abs() < 1e-6);
        let frame = state.step(60.0);
        // 60 s of a 240 s day = 6 hours.
        assert!((state.sky.time_of_day_hours - 18.0).abs() < 1e-4);
        assert!((frame.ocean_time - 60.0).abs() < 1e-6);
        assert!((frame.daylight - sky_colors(state.sky).daylight).abs() < 1e-6);
        assert!(
            frame.daylight < 1.0,
            "18:00 is past noon: {}",
            frame.daylight
        );
        // Stormy night: fog + particles, no daylight.
        let mut storm = EnvironmentState::from_preset(EnvironmentPreset::stormy_night());
        storm.day_length_secs = 0.0; // frozen at 23:00
        let frame = storm.step(1.0);
        assert!(frame.fog_density > 0.0);
        assert!(frame.weather_particle_count > 0);
        assert!((frame.daylight - 0.0).abs() < 1e-6);
        assert!((storm.sky.time_of_day_hours - 23.0).abs() < 1e-6);
    }

    #[test]
    fn step_ignores_invalid_dt() {
        let mut state = EnvironmentState::from_preset(EnvironmentPreset::sunny_day());
        state.step(f32::NAN);
        state.step(-5.0);
        assert!((state.sky.time_of_day_hours - 12.0).abs() < 1e-6);
        assert_eq!(state.ocean_time, 0.0);
    }

    #[test]
    fn time_of_day_wraps_past_midnight() {
        let mut state = EnvironmentState::from_preset(EnvironmentPreset::sunny_day());
        state.sky.time_of_day_hours = 23.0;
        state.step(120.0); // half a 240 s day = 12 h -> 11:00 next day
        assert!((state.sky.time_of_day_hours - 11.0).abs() < 1e-4);
    }
}
