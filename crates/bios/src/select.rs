//! Pick the layout for a board: vendor + model + BIOS version, exact. An unknown BIOS gets
//! no layout (`caps.ifr_layout = null`) and the app says "BIOS not mapped yet". Never the
//! nearest version: ASUS moves fields between releases (1804 -> 2604 shifts the whole block).

use crate::layout::Layout;
use std::path::Path;

const EMBEDDED: [(&str, &str); 2] = [
    ("asus-ocmr-1804.json", include_str!("../../../layouts/asus-ocmr-1804.json")),
    ("asus-ocmr-2604.json", include_str!("../../../layouts/asus-ocmr-2604.json")),
];

#[derive(Debug, Default, Clone)]
pub struct LayoutSet {
    layouts: Vec<Layout>,
}

fn vendor_key(v: &str) -> String {
    let lower = v.to_ascii_lowercase();
    if lower.contains("asus") {
        "asus".into()
    } else {
        lower.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
    }
}

fn model_key(m: &str) -> String {
    m.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase()
}

impl LayoutSet {
    /// The layouts compiled into the crate.
    pub fn embedded() -> Result<LayoutSet, String> {
        let mut layouts = Vec::new();
        for (name, text) in EMBEDDED {
            layouts.push(Layout::from_json(text).map_err(|e| format!("embedded layout {name}: {e}"))?);
        }
        Ok(LayoutSet { layouts })
    }

    /// All `*.json` layouts in a directory (for layouts shipped next to the app).
    pub fn from_dir(dir: &Path) -> Result<LayoutSet, String> {
        let mut layouts = Vec::new();
        let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut names: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
        names.sort();
        for p in names {
            let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            layouts.push(Layout::from_json(&text).map_err(|e| format!("{}: {e}", p.display()))?);
        }
        Ok(LayoutSet { layouts })
    }

    pub fn push(&mut self, l: Layout) {
        self.layouts.push(l);
    }

    pub fn all(&self) -> &[Layout] {
        &self.layouts
    }

    pub fn by_id(&self, id: &str) -> Option<&Layout> {
        self.layouts.iter().find(|l| l.id == id)
    }

    /// Exact match on vendor, model and BIOS version. A layout with no `boards` listed is
    /// never selected automatically.
    pub fn select(&self, vendor: &str, model: &str, bios_version: &str) -> Option<&Layout> {
        let (vk, mk) = (vendor_key(vendor), model_key(model));
        self.layouts.iter().find(|l| {
            vendor_key(&l.vendor) == vk && l.bios_version.trim() == bios_version.trim() && l.boards.iter().any(|b| model_key(b) == mk)
        })
    }
}
