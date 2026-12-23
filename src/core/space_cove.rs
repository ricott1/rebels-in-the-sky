use super::resources::Resource;
use super::utils::is_default;
use crate::core::{
    Population, Upgrade, UpgradeableElement, DAYS, MAX_SKILL, MAX_TAVERN_POPULATION, WEEKS,
};
use crate::types::{PlanetId, ResourceMap, StorableResourceMap, Tick};
use rand::prelude::Distribution;
use rand::{Rng, RngExt};
use rand_distr::weighted::WeightedIndex;
use serde::{Deserialize, Serialize};
use serde_repr::{Deserialize_repr, Serialize_repr};
use std::collections::{HashMap, HashSet};
use std::fmt::{self, Display};
use strum::Display;
use strum_macros::EnumIter;

/// How far back the tavern remembers rum and tournaments.
pub const TAVERN_MEMORY_DAYS: usize = 365;
pub const TAVERN_MEMORY: Tick = TAVERN_MEMORY_DAYS as Tick * DAYS;

// Values at which each attraction parameter is maxxed.
const MAX_DAILY_RUM: f32 = 500.0;
const MAX_YEARLY_RUM: f32 = 250.0 * TAVERN_MEMORY_DAYS as f32;
const MAX_YEARLY_TOURNAMENTS: f32 = TAVERN_MEMORY_DAYS as f32 / 7.0;

// Potential multiplier (relative to planet free pirates) with the
// cove parameters at zero, and with every parameter maxxed.
const MIN_POTENTIAL_MULTIPLIER: f32 = 0.5;
const MAX_POTENTIAL_MULTIPLIER: f32 = 1.25;

/// Sigmoid-like curve from 0 to 1: flat at 0 below 10% of `max`,
/// grows gently (smoothstep) up to 80% of `max`, then flat at 1.
fn attraction_curve(value: f32, max: f32) -> f32 {
    let t = ((value / max - 0.1) / 0.7).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct Tavern {
    // The tavern increases the cove asteroid population,
    // which in turns means that tick_free_pirates populate the asteroid with free pirates.
    pub upkeep_cost: ResourceMap,
    // Rum actually consumed each day, most recent last, covering at most TAVERN_MEMORY_DAYS.
    #[serde(default)]
    pub rum_history: Vec<u32>,
}

impl Tavern {
    pub fn record_daily_rum(&mut self, rum: u32) {
        self.rum_history.push(rum);
        let excess = self.rum_history.len().saturating_sub(TAVERN_MEMORY_DAYS);
        self.rum_history.drain(..excess);
    }

    /// One attraction curve per parameter: today's rum, rum over the last year,
    /// owner reputation, tournaments hosted in the cove over the last year.
    fn attraction_curves(&self, owner_reputation: f32, tournaments_last_year: usize) -> [f32; 4] {
        let daily_rum = self.rum_history.last().copied().unwrap_or_default();
        let yearly_rum: u32 = self.rum_history.iter().sum();
        [
            attraction_curve(daily_rum as f32, MAX_DAILY_RUM),
            attraction_curve(yearly_rum as f32, MAX_YEARLY_RUM),
            attraction_curve(owner_reputation, MAX_SKILL),
            attraction_curve(tournaments_last_year as f32, MAX_YEARLY_TOURNAMENTS),
        ]
    }

    /// Factor applied to the potential of the cove free pirates:
    /// MIN if any parameter is below 10% of its max, MAX only if all are above 80%.
    pub fn pirate_potential_multiplier(
        &self,
        owner_reputation: f32,
        tournaments_last_year: usize,
    ) -> f32 {
        let product: f32 = self
            .attraction_curves(owner_reputation, tournaments_last_year)
            .iter()
            .product();
        MIN_POTENTIAL_MULTIPLIER + (MAX_POTENTIAL_MULTIPLIER - MIN_POTENTIAL_MULTIPLIER) * product
    }

    pub fn refresh_populations(
        &self,
        owner_reputation: f32,
        tournaments_last_year: usize,
        rng: &mut impl Rng,
    ) -> HashMap<Population, u32> {
        // Per-slot fill chance is the average of the attraction curves.
        let curves = self.attraction_curves(owner_reputation, tournaments_last_year);
        let fill_chance = curves.iter().sum::<f32>() / curves.len() as f32;

        // Every race is equally likely: each human region gets weight 1,
        // every other race gets the number of human regions.
        let peoples = Population::all_peoples();
        let is_human = |p: &Population| matches!(p, Population::Human { .. });
        let num_regions = peoples.iter().filter(|p| is_human(p)).count();
        let weights = peoples
            .iter()
            .map(|p| if is_human(p) { 1 } else { num_regions });

        let mut populations = HashMap::default();
        if let Ok(distribution) = WeightedIndex::new(weights) {
            for _ in 0..MAX_TAVERN_POPULATION {
                if rng.random_range(0.0..1.0) < fill_chance {
                    let population = peoples[distribution.sample(rng)];
                    *populations.entry(population).or_insert(0) += 1;
                }
            }
        }

        populations
    }
}

#[derive(Debug, Display, Clone, Copy, Serialize_repr, Deserialize_repr, PartialEq)]
#[repr(u8)]
pub enum SpaceCoveState {
    UnderConstruction,
    Ready,
}

fn default_upgrades() -> HashSet<SpaceCoveUpgradeTarget> {
    HashSet::from([SpaceCoveUpgradeTarget::TeleportationPad])
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct SpaceCove {
    state: SpaceCoveState,
    pub planet_id: PlanetId,
    #[serde(default)]
    pub name: String,
    #[serde(skip_serializing_if = "is_default")]
    #[serde(default)]
    pub pending_upgrade: Option<Upgrade<SpaceCoveUpgradeTarget>>,
    #[serde(skip_serializing_if = "is_default")]
    #[serde(default = "default_upgrades")]
    pub upgrades: HashSet<SpaceCoveUpgradeTarget>,
    #[serde(skip_serializing_if = "is_default")]
    #[serde(default)]
    pub tavern: Option<Tavern>,
    #[serde(skip_serializing_if = "is_default")]
    #[serde(default)]
    pub resources: ResourceMap,
}

impl SpaceCove {
    pub fn under_construction(planet_id: PlanetId) -> Self {
        Self {
            state: SpaceCoveState::UnderConstruction,
            planet_id,
            name: String::new(),
            pending_upgrade: None,
            upgrades: HashSet::default(),
            tavern: None,
            resources: ResourceMap::default(),
        }
    }

    pub fn finish_contruction(&mut self) {
        self.state = SpaceCoveState::Ready;
        self.upgrades
            .insert(SpaceCoveUpgradeTarget::TeleportationPad);
    }

    pub fn is_ready(&self) -> bool {
        self.state == SpaceCoveState::Ready
    }

    pub fn has_stadium(&self) -> bool {
        self.upgrades.contains(&SpaceCoveUpgradeTarget::Stadium)
    }

    pub fn can_pay_tavern_upkeep(&self) -> bool {
        let rum_per_day = self
            .tavern
            .as_ref()
            .and_then(|tavern| tavern.upkeep_cost.get(&Resource::RUM).copied())
            .unwrap_or(0);
        self.resources.value(&Resource::RUM) >= rum_per_day
    }

    /// Draws the tavern's daily rum from the cove store, returning how much was
    /// actually available (less than rum-per-day when the store runs short).
    pub fn consume_daily_rum(&mut self) -> u32 {
        let rum_per_day = self
            .tavern
            .as_ref()
            .and_then(|tavern| tavern.upkeep_cost.get(&Resource::RUM).copied())
            .unwrap_or(0);
        let effective_rum = rum_per_day.min(self.resources.value(&Resource::RUM));
        self.resources.saturating_sub(Resource::RUM, effective_rum);
        if let Some(tavern) = self.tavern.as_mut() {
            tavern.record_daily_rum(effective_rum);
        }

        effective_rum
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, Serialize_repr, Deserialize_repr)]
#[repr(u8)]
pub enum SpaceCoveUpgradeTarget {
    Market,
    Stadium,
    Tavern,
    TeleportationPad, // NOTE: this exists also on the PlanetUpgradeTarget. We repeat it here for convenience
}

impl Display for SpaceCoveUpgradeTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TeleportationPad => write!(f, "Teleportation Pad"),
            Self::Market => write!(f, "Market"),
            Self::Stadium => write!(f, "Stadium"),
            Self::Tavern => write!(f, "Tavern"),
        }
    }
}

impl UpgradeableElement for SpaceCoveUpgradeTarget {
    fn next(&self) -> Option<Self> {
        None
    }

    fn previous(&self) -> Option<Self> {
        None
    }

    fn can_be_upgraded(&self) -> bool {
        true
    }

    fn upgrade_cost(&self) -> Vec<(Resource, u32)> {
        match self {
            Self::TeleportationPad => {
                vec![]
            }
            Self::Market => {
                vec![
                    (Resource::SATOSHI, 80_000),
                    (Resource::SCRAPS, 60),
                    (Resource::GOLD, 5),
                    (Resource::RUM, 25),
                ]
            }
            Self::Stadium => vec![
                (Resource::SATOSHI, 70_000),
                (Resource::SCRAPS, 220),
                (Resource::GOLD, 80),
            ],
            Self::Tavern => vec![
                (Resource::SATOSHI, 60_000),
                (Resource::SCRAPS, 100),
                (Resource::RUM, 150),
            ],
        }
    }

    fn upgrade_duration(&self) -> Tick {
        match self {
            Self::TeleportationPad => 0,
            Self::Market => 2 * DAYS,
            Self::Stadium => WEEKS,
            Self::Tavern => 3 * DAYS,
        }
    }

    fn description(&self) -> &str {
        match self {
            Self::TeleportationPad => "The teleportation pad allows to travel to the cove instantaneously for 1 Rum per pirate.",
            Self::Market => "A nice opportunity to trade your nice little goodies.",
            Self::Stadium => "Allows to organize tournaments in the space cove",
            Self::Tavern => "The best way to attract talented pirates to the cove",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_legacy_ready_cove_defaults_to_teleportation_pad() {
        let json = r#"{"state":1,"planet_id":"00000000-0000-0000-0000-000000000000"}"#;
        let cove: SpaceCove = serde_json::from_str(json).unwrap();
        assert!(cove.is_ready());
        assert!(cove
            .upgrades
            .contains(&SpaceCoveUpgradeTarget::TeleportationPad));
    }
}
