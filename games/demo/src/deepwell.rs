// SPDX-License-Identifier: AGPL-3.0-or-later
//! Deepwell: the rules of the bundled door game, kept free of storage and transport.
//!
//! Every local account keeps one delver. Each day the delver's lantern holds a fixed amount of
//! oil; exploring a level of the well burns one measure. Fights, shopping and climbing are free.
//! At the bottom hangs the Drowned Bell, a shared foe that the whole node wears down together.

use sha2::{Digest, Sha256};

pub const OIL_PER_DAY: i64 = 18;
pub const MAX_DEPTH: i64 = 10;
pub const MAX_LEVEL: i64 = 12;
pub const MAX_POTIONS: i64 = 5;
pub const POTION_PRICE: i64 = 12;
pub const MAX_GOLD: i64 = 10_000_000;
pub const MAX_COUNT: i64 = 1_000_000;
/// The Drowned Bell is fought as foe number zero; ordinary foes are numbered from one.
pub const BELL: i64 = 0;

pub const WEAPONS: [(&str, i64); 6] = [
    ("Bare fists", 0),
    ("Boathook", 40),
    ("Iron cleaver", 120),
    ("Wellsword", 320),
    ("Tidecutter", 800),
    ("Lantern glaive", 1800),
];

pub const ARMOR: [(&str, i64); 6] = [
    ("Patched coat", 0),
    ("Oilskin", 35),
    ("Cork mail", 110),
    ("Chain coat", 300),
    ("Diver's plate", 750),
    ("Bellguard", 1700),
];

/// Two kinds of foe live at each depth from 1 to 9.
const FOES: [[&str; 2]; 9] = [
    ["Gutter newt", "Bucket mimic"],
    ["Mosslurk", "Rope leech"],
    ["Rust crab", "Grey moth swarm"],
    ["Pale eel", "Lamp thief"],
    ["Silt wight", "Drowned miner"],
    ["Brine hound", "Coin-eyed toad"],
    ["Echo bat cloud", "Chain serpent"],
    ["Weeping mason", "Hollow knight"],
    ["Wellmother's child", "The Unlit"],
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Character {
    pub name: String,
    pub level: i64,
    pub xp: i64,
    pub hp: i64,
    pub max_hp: i64,
    pub gold: i64,
    pub weapon: i64,
    pub armor: i64,
    pub potions: i64,
    pub oil: i64,
    pub day: i64,
    pub depth: i64,
    pub deepest: i64,
    pub kills: i64,
    pub bells: i64,
    /// Foe number and its remaining health, while in a fight.
    pub foe: Option<(i64, i64)>,
}

/// The shared world the rules may read and change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct World {
    pub season: i64,
    pub bell_hp: i64,
    pub bell_max: i64,
    pub record: i64,
}

/// What one command changed beyond the acting character.
#[derive(Default)]
pub struct Outcome {
    pub log: Vec<String>,
    pub news: Vec<String>,
    /// Damage dealt to the Bell this command, credited to the actor for the season.
    pub bell_damage: i64,
    /// The Bell fell to this command; every contributor of the season earns a mark.
    pub bell_broken: bool,
}

pub struct Rng(u64);

impl Rng {
    pub fn seeded(parts: &[&[u8]]) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"Deepwell roll v1\0");
        for part in parts {
            hash.update((part.len() as u32).to_be_bytes());
            hash.update(part);
        }
        let digest = hash.finalize();
        Self(u64::from_be_bytes(digest[..8].try_into().expect("digest")))
    }

    fn next(&mut self) -> u64 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A uniform roll in `low..=high`.
    pub fn roll(&mut self, low: i64, high: i64) -> i64 {
        if high <= low {
            return low;
        }
        low + (self.next() % (high - low + 1) as u64) as i64
    }

    pub fn chance(&mut self, percent: i64) -> bool {
        self.roll(1, 100) <= percent
    }
}

pub fn max_hp_for(level: i64) -> i64 {
    20 + 10 * (level - 1)
}

/// Experience needed to rise from `level` to the next.
pub fn xp_to_next(level: i64) -> i64 {
    45 * level * level
}

pub fn inn_price(level: i64) -> i64 {
    3 * level
}

pub fn potion_heal(level: i64) -> i64 {
    12 + 4 * level
}

pub fn foe_name(foe: i64, depth: i64) -> &'static str {
    if foe == BELL {
        return "the Drowned Bell";
    }
    let depth = depth.clamp(1, 9) as usize;
    FOES[depth - 1][((foe - 1) & 1) as usize]
}

/// Health of an ordinary foe at a depth.
pub fn foe_max_hp(foe: i64, depth: i64) -> i64 {
    5 + 7 * depth + depth * depth / 2 + 4 * ((foe - 1) & 1)
}

fn foe_attack(depth: i64) -> i64 {
    1 + 3 * depth + depth * depth / 4
}

fn foe_xp(depth: i64) -> i64 {
    3 * depth * depth + 4 * depth
}

/// Season `n` Bell health.
pub fn bell_max_for(season: i64) -> i64 {
    300 + 300 * season
}

pub fn valid_name(name: &str) -> bool {
    (2..=16).contains(&name.len())
        && name.trim() == name
        && !name.contains("  ")
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'\''))
}

impl Character {
    pub fn new(name: String, day: i64) -> Self {
        Self {
            name,
            level: 1,
            xp: 0,
            hp: max_hp_for(1),
            max_hp: max_hp_for(1),
            gold: 15,
            weapon: 0,
            armor: 0,
            potions: 1,
            oil: OIL_PER_DAY,
            day,
            depth: 0,
            deepest: 0,
            kills: 0,
            bells: 0,
            foe: None,
        }
    }

    /// A new day refills the lantern and, outside a fight, heals the delver. Applied before every command and every view.
    pub fn dawn(&mut self, today: i64) -> bool {
        if today > self.day {
            self.day = today;
            self.oil = OIL_PER_DAY;
            if self.foe.is_none() {
                self.hp = self.max_hp;
            }
            return true;
        }
        false
    }

    pub fn place(&self) -> &'static str {
        match (self.foe, self.depth) {
            (Some(_), _) => "fight",
            (None, 0) => "town",
            (None, _) => "well",
        }
    }

    /// The summary other people may see on the profile page.
    pub fn summary(&self) -> String {
        let mut text = format!("{} · level {} delver", self.name, self.level);
        if self.deepest > 0 {
            text.push_str(&format!(" · depth {}", self.deepest));
        }
        if self.bells > 0 {
            text.push_str(&format!(
                " · {} bell mark{}",
                self.bells,
                plural(self.bells)
            ));
        }
        text
    }

    fn gain_xp(&mut self, amount: i64, out: &mut Outcome) {
        if self.level >= MAX_LEVEL {
            return;
        }
        self.xp += amount;
        while self.level < MAX_LEVEL && self.xp >= xp_to_next(self.level) {
            self.xp -= xp_to_next(self.level);
            self.level += 1;
            self.max_hp = max_hp_for(self.level);
            self.hp = self.max_hp;
            out.log.push(format!(
                "You feel the well's weight less. You are now level {}!",
                self.level
            ));
            if self.level >= 3 {
                out.news
                    .push(format!("{} rose to level {}.", self.name, self.level));
            }
        }
        if self.level >= MAX_LEVEL {
            self.xp = 0;
        }
    }

    fn defeated(&mut self, by: &str, out: &mut Outcome) {
        let lost = self.gold / 2;
        self.gold -= lost;
        self.hp = self.max_hp;
        self.oil = 0;
        self.foe = None;
        let depth = self.depth;
        self.depth = 0;
        out.log.push(format!(
            "{} drags you under. You wake in town, {lost} gold lighter, your lantern dry until dawn.",
            capitalize(by)
        ));
        out.news.push(format!(
            "{} was dragged under by {by} at depth {depth}.",
            self.name
        ));
    }

    /// The current foe answers. Returns false if the character fell.
    fn foe_strikes(&mut self, rng: &mut Rng, out: &mut Outcome) -> bool {
        let Some((foe, _)) = self.foe else {
            return true;
        };
        let depth = if foe == BELL { MAX_DEPTH } else { self.depth };
        let attack = foe_attack(depth);
        let blow = (rng.roll(attack / 2, attack) - 2 * self.armor).max(1);
        self.hp -= blow;
        let name = foe_name(foe, depth);
        if self.hp <= 0 {
            self.hp = 0;
            self.defeated(name, out);
            return false;
        }
        out.log
            .push(format!("{} hits you for {blow}.", capitalize(name)));
        true
    }

    /// Apply one command. `Err` carries a plain explanation and leaves everything unchanged.
    pub fn act(
        &mut self,
        world: &mut World,
        verb: &str,
        arg: Option<&str>,
        rng: &mut Rng,
    ) -> Result<Outcome, String> {
        let mut out = Outcome::default();
        match (verb, self.place()) {
            ("attack", "fight") => self.attack(world, rng, &mut out),
            ("flee", "fight") => {
                let (foe, _) = self.foe.expect("fight");
                let odds = if foe == BELL {
                    90
                } else {
                    (60 + 5 * self.level - 5 * self.depth).clamp(25, 90)
                };
                if rng.chance(odds) {
                    self.foe = None;
                    out.log.push("You slip away into the dark.".into());
                } else {
                    out.log.push("You stumble and cannot get away!".into());
                    self.foe_strikes(rng, &mut out);
                }
            }
            ("potion", place) => {
                if self.potions == 0 {
                    return Err("You have no tonic left.".into());
                }
                if self.hp >= self.max_hp {
                    return Err("You are already at full health.".into());
                }
                self.potions -= 1;
                let healed = potion_heal(self.level).min(self.max_hp - self.hp);
                self.hp += healed;
                out.log.push(format!(
                    "You drink a glowcap tonic and recover {healed} health."
                ));
                if place == "fight" {
                    self.foe_strikes(rng, &mut out);
                }
            }
            (_, "fight") => return Err("You are in a fight. Attack, drink a tonic or flee.".into()),
            ("name", _) => {
                let name = arg.ok_or("Choose a name.")?;
                if !valid_name(name) {
                    return Err(
                        "Names are 2 to 16 letters, digits, spaces, hyphens or apostrophes, starting with a letter."
                            .into(),
                    );
                }
                out.log
                    .push(format!("From now on the town knows you as {name}."));
                self.name = name.into();
            }
            ("descend", "town") => {
                let target = match arg {
                    None => 1,
                    Some(text) => text
                        .parse::<i64>()
                        .ok()
                        .filter(|d| (1..=self.deepest.max(1)).contains(d))
                        .ok_or("You can only descend to a depth you have already reached.")?,
                };
                self.depth = target;
                self.deepest = self.deepest.max(target);
                world.record = world.record.max(target);
                out.log.push(format!(
                    "You climb down the rope ladder to depth {target}. {}",
                    depth_line(target)
                ));
            }
            ("deeper", "well") => {
                if self.depth >= MAX_DEPTH {
                    return Err("There is nothing below the Bell.".into());
                }
                self.depth += 1;
                let depth = self.depth;
                out.log.push(format!(
                    "You go down to depth {depth}. {}",
                    depth_line(depth)
                ));
                if depth > self.deepest {
                    self.deepest = depth;
                    if depth > world.record {
                        world.record = depth;
                        if depth > 1 {
                            out.news.push(format!(
                                "{} is the first from this node to reach depth {depth}.",
                                self.name
                            ));
                        }
                    }
                }
            }
            ("climb", "well") => {
                self.depth = 0;
                out.log
                    .push("You haul yourself up into the lamplight of town.".into());
            }
            ("explore", "well") => self.explore(world, rng, &mut out)?,
            ("inn", "town") => {
                if self.hp >= self.max_hp {
                    return Err("You are already rested.".into());
                }
                let price = inn_price(self.level);
                if self.gold < price {
                    return Err(format!(
                        "A bed at the Lamplighter's Inn costs {price} gold."
                    ));
                }
                self.gold -= price;
                self.hp = self.max_hp;
                out.log.push(format!(
                    "You pay {price} gold and sleep soundly at the Lamplighter's Inn."
                ));
            }
            ("buy", "town") => self.buy(arg.unwrap_or_default(), &mut out)?,
            ("explore" | "deeper" | "climb", "town") => {
                return Err("You are in town. Descend into the well first.".into());
            }
            ("descend" | "inn" | "buy", "well") => {
                return Err("Climb back to town first.".into());
            }
            _ => return Err("That is not something you can do here.".into()),
        }
        Ok(out)
    }

    fn buy(&mut self, item: &str, out: &mut Outcome) -> Result<(), String> {
        let (slot, table) = match item {
            "potion" => {
                if self.potions >= MAX_POTIONS {
                    return Err(format!("You can carry only {MAX_POTIONS} tonics."));
                }
                if self.gold < POTION_PRICE {
                    return Err(format!("A tonic costs {POTION_PRICE} gold."));
                }
                self.gold -= POTION_PRICE;
                self.potions += 1;
                out.log.push(format!(
                    "The herbalist corks a glowcap tonic for you. ({}/{MAX_POTIONS})",
                    self.potions
                ));
                return Ok(());
            }
            "weapon" => (&mut self.weapon, &WEAPONS),
            "armor" => (&mut self.armor, &ARMOR),
            _ => return Err("The shop sells weapons, armor and tonics.".into()),
        };
        let next = *slot + 1;
        let Some((name, price)) = table.get(next as usize) else {
            return Err("The smith has nothing better for you.".into());
        };
        if self.gold < *price {
            return Err(format!("{name} costs {price} gold."));
        }
        self.gold -= price;
        *slot = next;
        out.log
            .push(format!("You buy the {name} for {price} gold."));
        Ok(())
    }

    fn explore(
        &mut self,
        world: &mut World,
        rng: &mut Rng,
        out: &mut Outcome,
    ) -> Result<(), String> {
        if self.oil <= 0 {
            return Err("Your lantern is dry. It refills at dawn.".into());
        }
        self.oil -= 1;
        let depth = self.depth;
        if depth == MAX_DEPTH {
            self.foe = Some((BELL, world.bell_hp));
            out.log.push(format!(
                "In the black water hangs the Drowned Bell, season {}. It has {} of {} strength left. It begins to toll.",
                world.season, world.bell_hp, world.bell_max
            ));
            return Ok(());
        }
        match rng.roll(1, 100) {
            1..=62 => {
                let foe = rng.roll(1, 2);
                let hp = foe_max_hp(foe, depth);
                self.foe = Some((foe, hp));
                let name = foe_name(foe, depth);
                out.log.push(format!(
                    "{} lunges out of the dark!",
                    capitalize(article(name))
                ));
            }
            63..=75 => {
                let found = rng.roll(3 * depth, 10 * depth);
                self.gold = (self.gold + found).min(MAX_GOLD);
                out.log
                    .push(format!("Behind a loose brick you find {found} gold."));
            }
            76..=83 => {
                let healed = (self.max_hp * 3 / 10).min(self.max_hp - self.hp);
                self.hp += healed;
                out.log.push(if healed > 0 {
                    format!("A glowcap spring trickles from the wall. You drink and recover {healed} health.")
                } else {
                    "A glowcap spring trickles from the wall. You are already hale.".into()
                });
            }
            84..=90 => {
                if self.potions < MAX_POTIONS {
                    self.potions += 1;
                    out.log
                        .push("A dead delver's satchel holds a sealed tonic. You take it.".into());
                } else {
                    let found = rng.roll(2 * depth, 5 * depth);
                    self.gold = (self.gold + found).min(MAX_GOLD);
                    out.log.push(format!(
                        "A dead delver's satchel holds a tonic you cannot carry, and {found} gold."
                    ));
                }
            }
            91..=96 => {
                let hurt = rng.roll(depth, 3 * depth).min(self.hp - 1);
                self.hp -= hurt;
                out.log.push(format!(
                    "A rotten rung gives way and you fall, losing {hurt} health."
                ));
            }
            _ => out.log.push(
                [
                    "Somewhere far below, a bell tolls once.",
                    "You hear your own name whispered back from the stones.",
                    "Scratched into the wall: \"the Bell remembers every hand\".",
                    "Your lantern gutters, then steadies.",
                ][rng.roll(0, 3) as usize]
                    .into(),
            ),
        }
        Ok(())
    }

    fn attack(&mut self, world: &mut World, rng: &mut Rng, out: &mut Outcome) {
        let (foe, mut hp) = self.foe.expect("fight");
        if foe == BELL {
            hp = world.bell_hp;
        }
        let mut blow = rng.roll(1, 4 + 3 * self.weapon) + self.level + 1;
        let critical = rng.chance(10);
        if critical {
            blow *= 2;
        }
        let blow = blow.min(hp);
        hp -= blow;
        let depth = if foe == BELL { MAX_DEPTH } else { self.depth };
        let name = foe_name(foe, depth);
        out.log.push(format!(
            "You {} {name} for {blow}.",
            if critical {
                "land a ringing blow on"
            } else {
                "hit"
            }
        ));
        if foe == BELL {
            world.bell_hp = hp;
            out.bell_damage = blow;
        }
        if hp > 0 {
            self.foe = Some((foe, hp));
            self.foe_strikes(rng, out);
            return;
        }
        self.foe = None;
        self.kills = (self.kills + 1).min(MAX_COUNT);
        if foe == BELL {
            let reward = 400 * world.season;
            self.gold = (self.gold + reward).min(MAX_GOLD);
            out.log.push(format!(
                "The Drowned Bell cracks and falls silent. The well shudders. You claim {reward} gold from the silt."
            ));
            out.news.push(format!(
                "{} silenced the Drowned Bell, season {}! Everyone who struck it earns a bell mark.",
                self.name, world.season
            ));
            out.bell_broken = true;
            world.season += 1;
            world.bell_max = bell_max_for(world.season);
            world.bell_hp = world.bell_max;
            self.gain_xp(foe_xp(MAX_DEPTH) * 3, out);
            return;
        }
        let gold = rng.roll(3 * depth, 8 * depth);
        self.gold = (self.gold + gold).min(MAX_GOLD);
        out.log.push(format!(
            "{} falls. You gain {} experience and {gold} gold.",
            capitalize(name),
            foe_xp(depth)
        ));
        self.gain_xp(foe_xp(depth), out);
    }
}

fn depth_line(depth: i64) -> &'static str {
    match depth {
        1..=2 => "Damp brick and the smell of old rain.",
        3..=4 => "The walls weep. Something skitters past your boots.",
        5..=6 => "Old mine shafts branch off into silence.",
        7..=8 => "The stones here are carved with faces.",
        9 => "Cold water laps at the ledge. The tolling is very close.",
        _ => "The well opens into a drowned cathedral. The Bell is here.",
    }
}

fn plural(n: i64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn article(name: &str) -> String {
    if name.starts_with("The ") || name.starts_with("the ") || name.contains('\'') {
        name.into()
    } else if name.starts_with(['A', 'E', 'I', 'O', 'U']) {
        format!("an {}", name.to_lowercase())
    } else {
        format!("a {}", name.to_lowercase())
    }
}

fn capitalize(text: impl AsRef<str>) -> String {
    let text = text.as_ref();
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world() -> World {
        World {
            season: 1,
            bell_hp: bell_max_for(1),
            bell_max: bell_max_for(1),
            record: 0,
        }
    }

    #[test]
    fn a_new_delver_can_survive_the_first_depth_with_some_care() {
        let mut survived = 0;
        for seed in 0..200u32 {
            let mut rng = Rng::seeded(&[&seed.to_be_bytes()]);
            let mut world = world();
            let mut hero = Character::new("Tester".into(), 0);
            hero.act(&mut world, "descend", None, &mut rng).unwrap();
            let mut alive = true;
            for _ in 0..6 {
                if hero.place() == "town" {
                    alive = false;
                    break;
                }
                if hero.hp < 8 {
                    break;
                }
                hero.act(&mut world, "explore", None, &mut rng).unwrap();
                while hero.place() == "fight" {
                    hero.act(&mut world, "attack", None, &mut rng).unwrap();
                }
            }
            if alive && hero.place() != "town" {
                survived += 1;
            }
        }
        assert!(
            survived > 150,
            "only {survived} of 200 careful runs survived depth 1"
        );
    }

    #[test]
    fn rules_refuse_without_changing_the_character() {
        let mut rng = Rng::seeded(&[b"x"]);
        let mut world = world();
        let mut hero = Character::new("Tester".into(), 0);
        let before = hero.clone();
        assert!(hero.act(&mut world, "explore", None, &mut rng).is_err());
        assert!(
            hero.act(&mut world, "buy", Some("weapon"), &mut rng)
                .is_err()
        );
        assert!(
            hero.act(&mut world, "name", Some(" bad"), &mut rng)
                .is_err()
        );
        assert!(
            hero.act(&mut world, "descend", Some("4"), &mut rng)
                .is_err()
        );
        assert_eq!(hero, before);
        hero.gold = 40;
        hero.act(&mut world, "buy", Some("weapon"), &mut rng)
            .unwrap();
        assert_eq!((hero.weapon, hero.gold), (1, 0));
    }

    #[test]
    fn dawn_refills_oil_and_defeat_empties_it() {
        let mut hero = Character::new("Tester".into(), 5);
        hero.oil = 0;
        assert!(!hero.dawn(5));
        assert!(hero.dawn(6));
        assert_eq!(hero.oil, OIL_PER_DAY);
        let mut out = Outcome::default();
        hero.gold = 11;
        hero.depth = 3;
        hero.defeated("a rust crab", &mut out);
        assert_eq!(
            (hero.oil, hero.gold, hero.depth, hero.hp),
            (0, 6, 0, hero.max_hp)
        );
    }

    #[test]
    fn levels_raise_health_and_stop_at_the_cap() {
        let mut hero = Character::new("Tester".into(), 0);
        let mut out = Outcome::default();
        hero.gain_xp(45, &mut out);
        assert_eq!((hero.level, hero.xp, hero.max_hp), (2, 0, 30));
        hero.gain_xp(1_000_000, &mut out);
        assert_eq!((hero.level, hero.xp), (MAX_LEVEL, 0));
    }

    #[test]
    fn the_bell_is_shared_and_breaking_it_starts_a_new_season() {
        let mut rng = Rng::seeded(&[b"bell"]);
        let mut world = world();
        world.bell_hp = 1;
        let mut hero = Character::new("Tester".into(), 0);
        hero.depth = MAX_DEPTH;
        hero.deepest = MAX_DEPTH;
        hero.act(&mut world, "explore", None, &mut rng).unwrap();
        assert_eq!(hero.foe, Some((BELL, 1)));
        let out = hero.act(&mut world, "attack", None, &mut rng).unwrap();
        assert!(out.bell_broken);
        assert_eq!(out.bell_damage, 1);
        assert_eq!((world.season, world.bell_hp), (2, bell_max_for(2)));
        assert_eq!(hero.foe, None);
    }

    #[test]
    fn names_are_short_and_plain() {
        assert!(valid_name("Mara"));
        assert!(valid_name("Old Tom-2"));
        assert!(!valid_name("x"));
        assert!(!valid_name("9lives"));
        assert!(!valid_name("a  b"));
        assert!(!valid_name("<script>"));
        assert!(!valid_name("seventeen letters"));
    }
}
