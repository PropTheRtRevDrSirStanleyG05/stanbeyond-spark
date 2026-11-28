//! Palette: the dropdown-friendly colour list for the sprite editor.

use crate::canvas::Rgba;
use serde::{Deserialize, Serialize};

/// A named palette: an ordered list of colours the editor panel shows
/// as a dropdown (labels are `#rrggbb` hex strings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Palette {
    pub name: String,
    pub colours: Vec<Rgba>,
}

impl Palette {
    pub fn new(name: &str, colours: Vec<Rgba>) -> Self {
        Self {
            name: name.to_string(),
            colours,
        }
    }

    /// The built-in 16-colour palette (index 0 black, 1 red — the
    /// canvas tests rely on index 1 being red).
    pub fn default_16() -> Self {
        Self::new(
            "Default 16",
            vec![
                Rgba::rgb(0, 0, 0),       // 0 black
                Rgba::rgb(255, 0, 0),     // 1 red
                Rgba::rgb(0, 255, 0),     // 2 green
                Rgba::rgb(0, 0, 255),     // 3 blue
                Rgba::rgb(255, 255, 0),   // 4 yellow
                Rgba::rgb(255, 128, 0),   // 5 orange
                Rgba::rgb(255, 0, 255),   // 6 magenta
                Rgba::rgb(0, 255, 255),   // 7 cyan
                Rgba::rgb(255, 255, 255), // 8 white
                Rgba::rgb(128, 128, 128), // 9 grey
                Rgba::rgb(128, 0, 0),     // 10 dark red
                Rgba::rgb(0, 128, 0),     // 11 dark green
                Rgba::rgb(0, 0, 128),     // 12 dark blue
                Rgba::rgb(128, 64, 0),    // 13 brown
                Rgba::rgb(255, 192, 203), // 14 pink
                Rgba::rgb(64, 64, 64),    // 15 dark grey
            ],
        )
    }

    /// Dropdown labels, one per colour.
    pub fn labels(&self) -> Vec<String> {
        self.colours.iter().map(|c| c.label()).collect()
    }

    pub fn add(&mut self, colour: Rgba) {
        if !self.colours.contains(&colour) {
            self.colours.push(colour);
        }
    }

    /// Remove a colour by index. Returns false out of range.
    pub fn remove(&mut self, index: usize) -> bool {
        if index < self.colours.len() {
            self.colours.remove(index);
            true
        } else {
            false
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_palette_has_16_colours_with_red_at_1() {
        let p = Palette::default_16();
        assert_eq!(p.colours.len(), 16);
        assert_eq!(p.colours[1], Rgba::rgb(255, 0, 0));
        assert_eq!(p.labels()[1], "#ff0000");
    }

    #[test]
    fn add_deduplicates_and_remove_bounds_checks() {
        let mut p = Palette::default_16();
        p.add(Rgba::rgb(1, 2, 3));
        assert_eq!(p.colours.len(), 17);
        p.add(Rgba::rgb(1, 2, 3));
        assert_eq!(p.colours.len(), 17, "duplicate not added twice");
        assert!(p.remove(16));
        assert_eq!(p.colours.len(), 16);
        assert!(!p.remove(99));
    }

    #[test]
    fn palette_json_round_trips() {
        let p = Palette::default_16();
        let back = Palette::from_json(&p.to_json().unwrap()).unwrap();
        assert_eq!(back, p);
    }
}
