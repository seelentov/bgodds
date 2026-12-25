//! Reads one JSON request per line on stdin, writes one JSON answer per line on stdout.
//! See `Request` and `Answer` for the format. Exits when stdin closes.

use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Serialize};
use taverngym::cards::{CardId, CardKind, db};
use taverngym::debug::{DebugCmd, run_debug};
use taverngym::rng::Rng;
use taverngym::script::script;
use taverngym::state::{DeityState, Minion};
use taverngym::types::Kw;
use taverngym::{Game, RulesConfig};

#[derive(Deserialize)]
struct Request {
    /// Tavern turn (1, 2, 3...), not the client's turn number.
    turn: u32,
    /// Players still in the game; decides the damage cap.
    alive: usize,
    me: Side,
    opp: Side,
    /// Also look for a better order of my warband.
    #[serde(default)]
    search: bool,
}

#[derive(Deserialize)]
struct Side {
    health: i32,
    armor: i32,
    tier: u8,
    #[serde(default)]
    powers: Vec<String>,
    #[serde(default)]
    trinkets: Vec<String>,
    /// Only in games with Aberrations.
    deity: Option<Deity>,
    /// What this player's Blood Gems give on top of +1/+1.
    #[serde(default)]
    gem_atk: i32,
    #[serde(default)]
    gem_hp: i32,
    board: Vec<Unit>,
    #[serde(default)]
    hand: Vec<Unit>,
}

#[derive(Deserialize)]
struct Deity {
    card: String,
    atk: i32,
    hp: i32,
}

#[derive(Deserialize, Clone)]
struct Unit {
    card: String,
    atk: i32,
    hp: i32,
    tier: u8,
    /// Keywords the minion has right now, in the engine's spelling.
    #[serde(default)]
    kw: Vec<String>,
    /// Card ids of the enchantments left by Magnetic cards and Dark Gifts.
    #[serde(default)]
    enchants: Vec<String>,
}

#[derive(Serialize)]
struct Answer {
    now: Odds,
    /// Present only when another order is clearly better.
    best: Option<Best>,
    /// Card ids the engine does not know; the odds ignore what they do.
    unknown: Vec<String>,
}

#[derive(Serialize)]
struct Best {
    /// Current board indices, left to right.
    order: Vec<usize>,
    odds: Odds,
}

#[derive(Serialize, Clone, Copy, Debug)]
struct Odds {
    win: f64,
    tie: f64,
    loss: f64,
    /// Average hero damage over all fights, not only the won or lost ones.
    dealt: f64,
    taken: f64,
    /// Chance that this fight kills me.
    die: f64,
}

impl Odds {
    fn score(&self) -> f64 {
        self.win + self.tie / 2.0 - self.die
    }
}

const ME: usize = 0;
const OPP: usize = 1;
const FINAL_FIGHTS: usize = 5000;
/// Smaller gains are within the noise and not worth moving minions for.
const MIN_GAIN: f64 = 0.02;

/// Keywords the client shows as tags; the rest (Cleave...) come from the engine's card.
const VISIBLE: [Kw; 9] = [
    Kw::TAUNT,
    Kw::DIVINE_SHIELD,
    Kw::WINDFURY,
    Kw::MEGA_WINDFURY,
    Kw::REBORN,
    Kw::VENOMOUS,
    Kw::POISONOUS,
    Kw::STEALTH,
    Kw::RESILIENT,
];

/// Magnetized cards and gifts sit on a minion as enchantments named after the card:
/// BG26_147e, BG31_176_Ge, BG34_170t2e.
fn attached_card(enchant: &str) -> Option<CardId> {
    let base = enchant
        .trim_end_matches(|c: char| c.is_ascii_digit())
        .strip_suffix('e')?;
    let id = db().find(base)?;
    let c = db().get(id);
    let magnetic = c.kind == CardKind::Minion && c.kw.has(Kw::MAGNETIC);
    ((magnetic || c.kind == CardKind::DarkGift) && script(id).is_some()).then_some(id)
}

/// A card without any effect, to stand in for one the engine does not know.
fn blank() -> &'static str {
    db().iter()
        .find(|c| {
            c.kind == CardKind::Minion
                && c.text.is_empty()
                && c.kw == Kw::NONE
                && script(c.cid).is_none()
        })
        .map(|c| c.id.as_str())
        .expect("the card table has a vanilla minion")
}

fn set_up(m: &mut Minion, u: &Unit) {
    let (atk, hp) = (u.atk.max(0), u.hp.max(1));
    (m.atk, m.hp, m.max_hp, m.tier) = (atk, hp, hp, u.tier);
    for k in VISIBLE {
        m.kw.clear(k);
    }
    for k in &u.kw {
        m.kw.set(Kw::from_name(k));
    }
    m.shield_hits = if m.kw.has(Kw::DIVINE_SHIELD) {
        m.shield_max.max(1)
    } else {
        0
    };
    for card in u.enchants.iter().filter_map(|e| attached_card(e)) {
        // One Dark Gift can leave two enchantments.
        let gift = db().get(card).kind == CardKind::DarkGift;
        if !(gift && m.attached.contains(&card)) {
            m.attach(card, 0);
        }
    }
}

fn build(req: &Request) -> Result<(Game, Vec<String>), String> {
    let cfg = RulesConfig {
        num_players: 2,
        record_log: false,
        ..RulesConfig::default()
    };
    let mut g = Game::new(1, cfg);
    let mut unknown = vec![];
    g.turn = req.turn.max(1);
    g.turn_alive = req.alive.max(2);
    for (p, side) in [(ME, &req.me), (OPP, &req.opp)] {
        let pl = &mut g.players[p];
        (pl.health, pl.armor, pl.tier) = (side.health, side.armor, side.tier.clamp(1, 7));
        // Otherwise a third copy added to the hand merges the three into a golden minion.
        pl.ended_turn = true;
        for (zone, units) in [("board", &side.board), ("hand", &side.hand)] {
            for u in units {
                let known = db()
                    .find(&u.card)
                    .is_some_and(|c| db().get(c).kind == CardKind::Minion);
                if !known {
                    unknown.push(u.card.clone());
                }
                let card = if known { u.card.as_str() } else { blank() };
                run_debug(
                    &mut g,
                    DebugCmd::AddMinion {
                        p,
                        zone: zone.into(),
                        card: card.into(),
                        pos: None,
                        golden: false,
                        atk: None,
                        hp: None,
                    },
                )?;
                let pl = &mut g.players[p];
                let m = match zone {
                    "board" => pl.board.last_mut(),
                    _ => pl.hand.last_mut().and_then(|h| h.item.as_minion_mut()),
                };
                set_up(m.ok_or("the minion was not added")?, u);
            }
        }
        g.players[p].ended_turn = false;
        // After the minions: their stats already include what these gave.
        for t in &side.trinkets {
            match db().find(t) {
                Some(c) if db().get(c).kind.is_trinket() => g.players[p].trinkets.push(c),
                _ => unknown.push(t.clone()),
            }
        }
        let pl = &mut g.players[p];
        (pl.stats.gem_atk, pl.stats.gem_hp) = (side.gem_atk, side.gem_hp);
        // The engine deals its own random Deity: replace or remove it.
        pl.deity = None;
        if let Some(d) = &side.deity {
            match db().find(&d.card) {
                Some(card) => {
                    pl.deity = Some(DeityState {
                        card,
                        // The client sends 0/0 until the first bonus.
                        atk: d.atk.max(1),
                        hp: d.hp.max(1),
                        golden: false,
                        reborn: false,
                    })
                }
                None => unknown.push(d.card.clone()),
            }
        }
        for (slot, card) in side.powers.iter().enumerate() {
            let cmd = DebugCmd::SetHeroPower {
                p,
                slot,
                card: card.clone(),
            };
            if run_debug(&mut g, cmd).is_err() {
                unknown.push(card.clone());
            }
        }
    }
    unknown.sort();
    unknown.dedup();
    Ok((g, unknown))
}

fn fight(base: &Game, order: &[usize], fights: usize, seed: u64) -> Odds {
    let mut ordered = base.clone();
    let board = &base.players[ME].board;
    ordered.players[ME].board = order.iter().map(|&i| board[i].clone()).collect();
    let life = |g: &Game, p: usize| g.players[p].health + g.players[p].armor;
    let (my_life, opp_life) = (life(base, ME), life(base, OPP));

    let (mut win, mut loss, mut die) = (0, 0, 0);
    let (mut dealt, mut taken) = (0, 0);
    for i in 0..fights {
        let mut g = ordered.clone();
        g.rng = Rng::new(
            seed.wrapping_add(i as u64)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
        let out = g.simulate_combat(ME, Some(OPP), None);
        win += (out.winner == 0) as usize;
        loss += (out.winner == 1) as usize;
        g.apply_combat_result(ME, Some(OPP), out);
        dealt += (opp_life - life(&g, OPP)).max(0);
        taken += (my_life - life(&g, ME)).max(0);
        die += (g.players[ME].health <= 0) as usize;
    }
    let share = |x: usize| x as f64 / fights as f64;
    Odds {
        win: share(win),
        tie: share(fights - win - loss),
        loss: share(loss),
        dealt: dealt as f64 / fights as f64,
        taken: taken as f64 / fights as f64,
        die: share(die),
    }
}

/// `fight` for every order, on all cores but two: the game is running too.
fn fight_all(base: &Game, orders: &[Vec<usize>], fights: usize, seed: u64) -> Vec<Odds> {
    let threads =
        std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1));
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, Odds)> = std::thread::scope(|s| {
        let work = || {
            let mut mine = vec![];
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(order) = orders.get(i) else {
                    return mine;
                };
                mine.push((i, fight(base, order, fights, seed)));
            }
        };
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
            .collect()
    });
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, o)| o).collect()
}

fn permutations(n: usize) -> Vec<Vec<usize>> {
    let mut all = vec![vec![]];
    for i in 0..n {
        all = all
            .into_iter()
            .flat_map(|p: Vec<usize>| {
                (0..=p.len()).map(move |at| {
                    let mut q = p.clone();
                    q.insert(at, i);
                    q
                })
            })
            .collect();
    }
    all
}

/// Try every order with a few fights, then the promising ones with more.
fn search(base: &Game, current: &[usize]) -> (Odds, Option<Best>) {
    let mut orders = permutations(current.len());
    for (round, (fights, keep)) in [(30, 200), (400, 20), (2000, 3)].into_iter().enumerate() {
        let odds = fight_all(base, &orders, fights, round as u64 + 1);
        let mut ranked: Vec<_> = orders.into_iter().zip(odds).collect();
        ranked.sort_by(|a, b| b.1.score().total_cmp(&a.1.score()));
        ranked.truncate(keep);
        orders = ranked.into_iter().map(|(o, _)| o).collect();
    }
    // Fresh fights for the finalists: the numbers that won the rounds above are too good.
    orders.insert(0, current.to_vec());
    let odds = fight_all(base, &orders, FINAL_FIGHTS, 99);
    let now = odds[0];
    let best = orders
        .into_iter()
        .zip(odds)
        .max_by(|a, b| a.1.score().total_cmp(&b.1.score()))
        .filter(|(_, o)| o.score() - now.score() >= MIN_GAIN)
        .map(|(order, odds)| Best { order, odds });
    (now, best)
}

fn answer(line: &str) -> Result<Answer, String> {
    let req: Request = serde_json::from_str(line).map_err(|e| e.to_string())?;
    let (game, unknown) = build(&req)?;
    let current: Vec<usize> = (0..req.me.board.len()).collect();
    let (now, best) = if req.search && current.len() > 1 {
        search(&game, &current)
    } else {
        (fight_all(&game, &[current], FINAL_FIGHTS, 99)[0], None)
    };
    Ok(Answer { now, best, unknown })
}

fn main() {
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        let result = catch_unwind(AssertUnwindSafe(|| answer(&line)))
            .unwrap_or_else(|_| Err("the engine crashed on this board".into()));
        let text = match result {
            Ok(a) => serde_json::to_string(&a).expect("plain data"),
            Err(e) => serde_json::json!({ "error": e }).to_string(),
        };
        if writeln!(out, "{text}").and_then(|_| out.flush()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(card: &str, atk: i32, hp: i32, kw: &[&str]) -> serde_json::Value {
        serde_json::json!({"card": card, "atk": atk, "hp": hp, "tier": 1, "kw": kw})
    }

    fn ask(
        me: Vec<serde_json::Value>,
        opp: Vec<serde_json::Value>,
        health: i32,
        search: bool,
    ) -> Answer {
        let side = |board, health| serde_json::json!({"health": health, "armor": 0, "tier": 3, "board": board});
        let req = serde_json::json!({
            "turn": 12, "alive": 4, "search": search, "me": side(me, health), "opp": side(opp, 30),
        });
        answer(&req.to_string()).unwrap()
    }

    #[test]
    fn stats_and_keywords_decide_the_fight() {
        let v = blank();
        let a = ask(
            vec![unit(v, 5, 5, &[])],
            vec![unit(v, 1, 1, &[])],
            10,
            false,
        );
        assert_eq!((a.now.win, a.now.dealt), (1.0, 4.0)); // tavern tier 3 + minion tier 1
        let a = ask(vec![unit(v, 1, 1, &[])], vec![unit(v, 5, 5, &[])], 4, false);
        assert_eq!((a.now.loss, a.now.die, a.now.taken), (1.0, 1.0, 4.0));
        let a = ask(
            vec![unit(v, 5, 5, &[])],
            vec![unit(v, 5, 5, &[])],
            10,
            false,
        );
        assert_eq!(a.now.tie, 1.0);
        let a = ask(
            vec![unit(v, 5, 5, &["DIVINE_SHIELD"])],
            vec![unit(v, 5, 5, &[])],
            10,
            false,
        );
        assert_eq!(a.now.win, 1.0);
    }

    #[test]
    fn unknown_card_is_reported_and_still_fights() {
        let a = ask(
            vec![unit("NOPE_1", 9, 9, &[])],
            vec![unit(blank(), 1, 1, &[])],
            10,
            false,
        );
        assert_eq!((a.now.win, a.unknown), (1.0, vec!["NOPE_1".to_string()]));
    }

    #[test]
    fn three_copies_stay_apart() {
        let copy = || unit("BG27_556", 4, 5, &[]);
        let side = serde_json::json!({"health": 30, "armor": 0, "tier": 3, "board": [copy(), copy()], "hand": [copy()]});
        let req = serde_json::json!({"turn": 7, "alive": 8, "me": side, "opp": side});
        let (g, _) = build(&serde_json::from_value(req).unwrap()).unwrap();
        for p in [ME, OPP] {
            assert_eq!((g.players[p].board.len(), g.players[p].hand.len()), (2, 1));
        }
    }

    #[test]
    fn deity_awakens_after_four_aberrations_die() {
        let small = || unit("BG36_099", 1, 1, &[]); // Brain Rotter, an Aberration
        let fight = |deity: serde_json::Value| {
            let me = serde_json::json!({"health": 30, "armor": 0, "tier": 3, "board": [unit(blank(), 5, 9, &[])]});
            let opp = serde_json::json!({"health": 30, "armor": 0, "tier": 3, "deity": deity,
                "board": [small(), small(), small(), small()]});
            let req = serde_json::json!({"turn": 12, "alive": 4, "me": me, "opp": opp});
            answer(&req.to_string()).unwrap().now
        };
        assert_eq!(fight(serde_json::Value::Null).win, 1.0);
        let deity = serde_json::json!({"card": "BGFYM_000", "atk": 50, "hp": 50});
        assert_eq!(fight(deity).loss, 1.0);
    }

    #[test]
    fn enchantment_names_lead_to_magnetic_cards() {
        let id = |e| attached_card(e).map(|c| db().get(c).id.as_str());
        assert_eq!(id("BG34_170t2e"), Some("BG34_170t2"));
        assert_eq!(id("BG31_176_Ge"), Some("BG31_176_G"));
        assert_eq!(
            id("BG36_MidGameEffect_000t10e2"),
            Some("BG36_MidGameEffect_000t10")
        );
        assert_eq!(id("BG25_022e"), None); // an ordinary buff
    }

    #[test]
    fn search_puts_the_poisonous_minion_first() {
        // The big minion must fall to poison before it kills the rest.
        let v = blank();
        let me = vec![
            unit(v, 1, 30, &[]),
            unit(v, 1, 30, &[]),
            unit(v, 1, 1, &["POISONOUS"]),
        ];
        let a = ask(me, vec![unit(v, 20, 40, &[])], 40, true);
        let best = a.best.expect("a better order exists");
        assert_eq!(best.order[0], 2);
        assert!(
            best.odds.win > a.now.win + 0.1,
            "{:?} vs {:?}",
            best.odds,
            a.now
        );
    }

    #[test]
    fn permutations_are_complete() {
        let mut p = permutations(5);
        p.sort();
        p.dedup();
        assert_eq!(p.len(), 120);
    }
}
