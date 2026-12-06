//! The hotbar: the clusters the user opened, as tiles at the left, kept in
//! storage in the order the user left them.


use portix_extension::ui::HotbarItem;
use serde::{Deserialize, Serialize};

/// Where the tiles are stored.
pub const KEY: &str = "hotbar";

/// Tile colors; white letters read on each at 4.5:1 or more.
pub const PALETTE: [u32; 8] = [0x2563eb, 0x7c3aed, 0xc026d3, 0xdc2626, 0xc2410c, 0x15803d, 0x0f766e, 0xa16207];

/// A cluster in the hotbar: `id` is its target and context (see
/// [`cluster_id`]), `target` the first part alone, `title` the context.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tile {
    pub id: String,
    pub target: String,
    pub title: String,
}

impl Tile {
    pub fn new(target: &str, context: &str) -> Tile {
        Tile { id: cluster_id(target, context), target: target.into(), title: context.into() }
    }
}

/// A cluster's id: `target` ("local", "server/<profile id>" or
/// "saved/<name>") and the context, joined by `/`.
pub fn cluster_id(target: &str, context: &str) -> String {
    format!("{target}/{context}")
}

/// Up to three letters for a tile: the initials of the words in the
/// context's last part (after its last `/` or `:`), or its first two
/// letters when it is one word.
pub fn short(context: &str) -> String {
    let last = context.rsplit(['/', ':']).next().unwrap_or(context);
    let words: Vec<&str> = last.split(['-', '_', '.', ' ']).filter(|w| !w.is_empty()).collect();
    let letters: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(2).collect(),
        many => many.iter().take(3).filter_map(|w| w.chars().next()).collect(),
    };
    letters.to_uppercase().chars().take(3).collect()
}

/// A steady color for a cluster: FNV-1a of its id picks one of [`PALETTE`].
pub fn color(id: &str) -> u32 {
    let hash = id.bytes().fold(0x811c9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x01000193));
    PALETTE[hash as usize % PALETTE.len()]
}

pub fn parse(stored: &str) -> Vec<Tile> {
    serde_json::from_str(stored).unwrap_or_default()
}

pub fn store(tiles: &[Tile]) -> String {
    serde_json::to_string(tiles).unwrap_or_default()
}

/// The tiles whose target still exists: a removed SSH profile or saved
/// connection takes its clusters with it.
pub fn keep_known(tiles: Vec<Tile>, known: impl Fn(&str) -> bool) -> Vec<Tile> {
    tiles.into_iter().filter(|t| known(&t.target)).collect()
}

/// What the desktop sent from the hotbar.
#[derive(Debug, PartialEq)]
pub enum Event {
    Open(String),
    Remove(String),
    Move(String, usize),
    Add,
}

/// Reads an event value; `move:` splits on its last `:`, since a context
/// name may have colons of its own.
pub fn event(value: &str) -> Option<Event> {
    if value == "add" {
        return Some(Event::Add);
    }
    if let Some(id) = value.strip_prefix("open:") {
        return Some(Event::Open(id.into()));
    }
    if let Some(id) = value.strip_prefix("remove:") {
        return Some(Event::Remove(id.into()));
    }
    let (id, to) = value.strip_prefix("move:")?.rsplit_once(':')?;
    Some(Event::Move(id.into(), to.parse().ok()?))
}

/// Puts tile `id` at place `to`, or last when `to` is past the end.
pub fn moved(tiles: &mut Vec<Tile>, id: &str, to: usize) {
    if let Some(from) = tiles.iter().position(|t| t.id == id) {
        let t = tiles.remove(from);
        tiles.insert(to.min(tiles.len()), t);
    }
}

/// After the tile at `removed_at` went: the one now there, else the one
/// before it, else none.
pub fn after_remove(tiles: &[Tile], removed_at: usize) -> Option<String> {
    tiles.get(removed_at).or_else(|| tiles.last()).map(|t| t.id.clone())
}

/// The tiles as the hotbar shows them; `alert` says what failed last in a cluster.
pub fn items(tiles: &[Tile], alert: impl Fn(&str) -> Option<String>) -> Vec<HotbarItem> {
    tiles.iter().map(|t| HotbarItem { id: t.id.clone(), short: short(&t.title), color: color(&t.id), title: t.title.clone(), alert: alert(&t.id).unwrap_or_default() }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(id: &str) -> Tile {
        let (target, context) = id.rsplit_once('/').unwrap();
        Tile::new(target, context)
    }

    fn ids(t: &[Tile]) -> Vec<&str> {
        t.iter().map(|t| t.id.as_str()).collect()
    }

    #[test]
    fn ids_name_the_target_and_context() {
        assert_eq!(cluster_id("local", "dev"), "local/dev");
        assert_eq!(cluster_id("server/42", "arn:aws:eks:x:1:cluster/prod"), "server/42/arn:aws:eks:x:1:cluster/prod");
        let t = Tile::new("saved/eu/prod", "arn:aws:eks:x:1:cluster/prod");
        assert_eq!((t.id.as_str(), t.target.as_str(), t.title.as_str()), ("saved/eu/prod/arn:aws:eks:x:1:cluster/prod", "saved/eu/prod", "arn:aws:eks:x:1:cluster/prod"));
    }

    #[test]
    fn short_is_initials_of_the_last_part() {
        assert_eq!(short("arn:aws:eks:eu-west-1:210226350:cluster/prod-eu"), "PE");
        assert_eq!(short("kind-dev"), "KD");
        assert_eq!(short("prod"), "PR");
        assert_eq!(short("x"), "X");
        assert_eq!(short("ü-cluster"), "ÜC");
        assert_eq!(short("a-b-c-d"), "ABC");
        assert_eq!(short("gke_proj_zone_main"), "GPZ");
        assert!(!short("").is_empty() && !short("--").is_empty());
    }

    #[test]
    fn colors_are_steady_and_from_the_palette() {
        assert_eq!(color("local/dev"), color("local/dev"));
        assert!(PALETTE.contains(&color("anything")));
        assert_ne!(color("local/a"), color("local/b"), "neighbours usually differ");
    }

    #[test]
    fn tiles_round_trip_and_unknown_targets_go() {
        let t = vec![tile("local/a"), tile("server/1/b")];
        assert_eq!(parse(&store(&t)), t);
        assert!(parse("nope").is_empty());
        assert_eq!(ids(&keep_known(vec![tile("server/gone/x"), tile("local/y")], |t| t == "local")), ["local/y"]);
    }

    #[test]
    fn events_split_on_the_last_colon() {
        assert_eq!(event("open:server/1/ctx:with:colons"), Some(Event::Open("server/1/ctx:with:colons".into())));
        assert_eq!(event("remove:local/a"), Some(Event::Remove("local/a".into())));
        assert_eq!(event("move:local/a:9"), Some(Event::Move("local/a".into(), 9)));
        assert_eq!(event("move:local/a:x"), None);
        assert_eq!(event("add"), Some(Event::Add));
        assert_eq!(event("other"), None);
    }

    #[test]
    fn moving_clamps_and_ignores_unknown_tiles() {
        let mut t = vec![tile("local/a"), tile("local/b"), tile("local/c")];
        moved(&mut t, "local/a", 9);
        assert_eq!(ids(&t), ["local/b", "local/c", "local/a"]);
        moved(&mut t, "local/a", 0);
        assert_eq!(ids(&t), ["local/a", "local/b", "local/c"]);
        moved(&mut t, "local/zz", 1);
        assert_eq!(ids(&t), ["local/a", "local/b", "local/c"]);
    }

    #[test]
    fn after_a_removal_the_next_tile_opens() {
        let t = vec![tile("local/a"), tile("local/c")]; // b was at 1 and is gone
        assert_eq!(after_remove(&t, 1).as_deref(), Some("local/c"));
        assert_eq!(after_remove(&t[..1], 1).as_deref(), Some("local/a"));
        assert_eq!(after_remove(&[], 0), None);
    }

    #[test]
    fn items_carry_short_color_and_title() {
        let i = items(&[tile("local/kind-dev"), tile("local/prod")], |id| if id == "local/prod" { Some("connection refused".into()) } else { None });
        assert_eq!((i[0].short.as_str(), i[0].title.as_str(), i[0].color, i[0].alert.as_str()), ("KD", "kind-dev", color("local/kind-dev"), ""));
        assert_eq!(i[1].alert, "connection refused");
    }
}
