using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using BepInEx;
using BepInEx.Logging;
using Newtonsoft.Json;
using UnityEngine;

namespace BgOdds
{
    // The names below are the JSON the bgodds program reads and writes.
    class Request { public int turn, alive; public Side me, opp; public bool search; }
    class Side { public int health, armor, tier, gem_atk, gem_hp; public Deity deity; public List<string> powers, trinkets; public List<Unit> board, hand; }
    class Deity { public string card; public int atk, hp; }
    class Unit { public string card; public int atk, hp, tier; public List<string> kw, enchants; }
    class Answer { public Odds now; public Best best; public List<string> unknown; public string error; }
    class Best { public List<int> order; public Odds odds; }
    class Odds { public float win, tie, loss, dealt, taken, die; }

    [BepInPlugin("seelentov.bgodds", "BgOdds", "0.1.0")]
    public class Plugin : BaseUnityPlugin
    {
        const float PollInterval = 0.1f;
        // The opponent's minions appear one by one: wait until the board stops changing, longer while it is empty.
        const int StablePolls = 3, EmptyPolls = 20;

        const int MaxAge = 4;   // turns; odds against an older warband say little and look far too good

        internal static ManualLogSource Log;
        Calculator calculator;
        string historyPath;
        float nextPoll;
        bool failed;

        GameState game;
        class Seen { public int Turn; public Side Side; }
        readonly Dictionary<int, Seen> seen = new Dictionary<int, Seen>();   // playerId -> warband in our last fight

        // tavern
        string asked;
        List<Card> askedBoard;
        class Question { public string Title; public List<Card> Board; }

        // combat
        string candidate;
        int samePolls;
        bool snapped;
        Fight fight;
        class Fight { public int Opponent, Turn; public string Request, Answer; }

        string text;
        List<(Card card, int place)> places = new List<(Card, int)>();

        void Awake()
        {
            Log = Logger;
            var folder = Path.GetDirectoryName(Info.Location);
            calculator = new Calculator(Path.Combine(folder, "bgodds"));
            historyPath = Path.Combine(folder, "fights.jsonl");
        }

        void Update()
        {
            if (Time.unscaledTime < nextPoll) return;
            nextPoll = Time.unscaledTime + PollInterval;
            try { Poll(); failed = false; }
            catch (Exception e)
            {
                if (!failed) Log.LogError(e);   // once, not ten times a second
                failed = true;
            }
        }

        void Poll()
        {
            var gs = GameState.Get();
            if (gs != game) { game = gs; Reset(); }
            if (gs == null || GameMgr.Get() == null || !GameMgr.Get().IsBattlegrounds() || GameMgr.Get().IsBattlegroundDuoGame()
                || gs.IsMulliganManagerActive() || gs.IsGameOver()) { text = null; places.Clear(); return; }
            var entity = gs.GetGameEntity();
            var me = gs.GetFriendlySidePlayer();
            var opposing = gs.GetOpposingSidePlayer();
            if (entity == null || me?.GetHero() == null || opposing == null) return;

            if (entity.IsInBattlegroundsCombatPhase()) Combat(gs, me, opposing);
            else if (entity.IsInBattlegroundsShopPhase()) Tavern(gs, me);

            if (calculator.TryGet(out var job)) Show(job);
        }

        void Reset()
        {
            seen.Clear();
            asked = candidate = text = null;
            fight = null;
            snapped = false;
            places.Clear();
        }

        void Tavern(GameState gs, Player me)
        {
            if (snapped || candidate != null) { snapped = false; candidate = null; asked = null; text = null; }
            RecordResult(me);

            int next = me.GetTag(GAME_TAG.NEXT_OPPONENT_PLAYER_ID);
            var cards = Minions(global::Player.Side.FRIENDLY);
            if (askedBoard != null && !cards.SequenceEqual(askedBoard)) places.Clear();   // the numbers are for another order
            if (!seen.TryGetValue(next, out var last))
            {
                asked = null;
                text = next == 0 ? null : $"vs {HeroName(gs, next)}: warband not seen yet";
                return;
            }
            int age = Turn(gs) - last.Turn;
            var title = $"vs {HeroName(gs, next)}, seen {age} turn{(age == 1 ? "" : "s")} ago";
            if (age > MaxAge)
            {
                asked = null;
                text = title + ": too old to tell";
                return;
            }
            Refresh(gs, next, last.Side);
            var request = JsonConvert.SerializeObject(new Request { turn = Turn(gs), alive = Alive(gs), me = Mine(gs, me, cards), opp = last.Side, search = true });
            if (request == asked) return;
            asked = request;
            askedBoard = cards;
            calculator.Ask(request, new Question { Title = title, Board = cards });
        }

        void Combat(GameState gs, Player me, Player opposing)
        {
            places.Clear();
            // On each side this tag holds the player whose warband is on screen.
            int vs = opposing.GetTag(GAME_TAG.BACON_CURRENT_COMBAT_PLAYER_ID);
            if (snapped || vs == 0 || vs == me.GetPlayerId()) return;
            var mine = Minions(global::Player.Side.FRIENDLY);
            var theirs = Minions(global::Player.Side.OPPOSING);
            bool started = mine.Concat(theirs).Any(c => c.GetEntity().HasTag(GAME_TAG.ATTACKING));
            if (!started)
            {
                var side = Describe(gs, opposing, theirs, new List<Card>());
                Refresh(gs, vs, side);
                var now = JsonConvert.SerializeObject(new Request { turn = Turn(gs), alive = Alive(gs), me = Mine(gs, me, mine), opp = side });
                samePolls = now == candidate ? samePolls + 1 : 0;
                candidate = now;
                if (samePolls < (theirs.Count == 0 ? EmptyPolls : StablePolls)) return;
            }
            if (candidate == null) return;   // joined in the middle of a fight
            snapped = true;
            var opponent = JsonConvert.DeserializeObject<Request>(candidate).opp;
            seen[vs] = new Seen { Turn = Turn(gs), Side = opponent };
            fight = new Fight { Opponent = vs, Turn = Turn(gs), Request = candidate };
            Log.LogInfo($"Turn {fight.Turn}: fighting player {vs}, {mine.Count} against {theirs.Count} minions, {(started ? "attacks have begun" : "board is stable")}");
            calculator.Ask(candidate, fight);
            text = null;
        }

        void Show(Calculator.Job job)
        {
            var a = JsonConvert.DeserializeObject<Answer>(job.Answer);
            if (!string.IsNullOrEmpty(a.error)) { text = "bgodds: " + a.error; Log.LogWarning(a.error + " " + job.Request); return; }
            if (job.Tag is Fight f)
            {
                f.Answer = job.Answer;
                if (f == fight && snapped) text = "This fight\n" + Describe(a.now) + Unknown(a);
                return;
            }
            var q = (Question)job.Tag;
            if (job.Request != asked) return;   // the board has changed since
            text = q.Title + "\n" + Describe(a.now);
            places.Clear();
            if (a.best != null)
            {
                text += "\n\nBetter order (numbers on your minions)\n" + Describe(a.best.odds);
                for (int place = 0; place < a.best.order.Count; place++) places.Add((q.Board[a.best.order[place]], place + 1));
            }
            text += Unknown(a);
        }

        static string Describe(Odds o) =>
            $"Win {o.win:P0}   Tie {o.tie:P0}   Loss {o.loss:P0}\nDamage +{o.dealt:0.0} / -{o.taken:0.0}   Death {o.die:P0}";

        static string Unknown(Answer a) =>
            a.unknown == null || a.unknown.Count == 0 ? "" : "\n\nNot simulated: " + string.Join(", ", a.unknown);

        // Prediction and outcome side by side, to check how well the odds hold.
        void RecordResult(Player me)
        {
            if (fight?.Answer == null) return;
            var history = PlayerLeaderboardManager.Get()?.GetRecentCombatHistoryForPlayer(me.GetPlayerId());
            if (history == null || history.Count < fight.Turn) return;   // one entry per turn
            var r = history.Last();
            // Nobody takes damage in a won fight against a dead player's ghost: it looks like a tie.
            var result = r.damageTarget == r.ownerId ? "loss" : r.damageTarget == r.opponentId ? "win" : "tie";
            bool save = r.opponentId == fight.Opponent && !r.opponentIsOddManOut;
            Log.LogInfo($"Turn {fight.Turn}: {result} against player {r.opponentId}, damage {r.damage}{(save ? "" : ", not saved: a ghost or another opponent")}");
            if (save) File.AppendAllText(historyPath, $"{{\"result\":\"{result}\",\"damage\":{r.damage},\"answer\":{fight.Answer},\"request\":{fight.Request}}}\n");
            fight = null;
        }

        // ---------- reading the game ----------

        static int Turn(GameState gs) => (gs.GetTurn() + 1) / 2;   // the client counts the tavern and the fight separately

        static Entity Hero(GameState gs, int playerId) => gs.GetPlayerInfoMap().TryGetValue(playerId, out var info) ? info?.GetPlayerHero() : null;
        static string HeroName(GameState gs, int playerId) => Hero(gs, playerId)?.GetName() ?? "?";
        static int Alive(GameState gs) => gs.GetPlayerInfoMap().Values.Count(i => i?.GetPlayerHero() != null && i.GetPlayerHero().GetCurrentHealth() > 0);

        static void Refresh(GameState gs, int playerId, Side side)
        {
            var hero = Hero(gs, playerId);
            if (hero == null) return;
            side.health = hero.GetCurrentHealth();
            side.armor = hero.GetArmor();
            side.tier = hero.GetTag(GAME_TAG.PLAYER_TECH_LEVEL);
        }

        static Side Mine(GameState gs, Player me, List<Card> board)
        {
            var side = Describe(gs, me, board, Cards<ZoneHand>(global::Player.Side.FRIENDLY));
            side.health = me.GetHero().GetCurrentHealth();
            side.armor = me.GetHero().GetArmor();
            side.tier = me.GetTag(GAME_TAG.PLAYER_TECH_LEVEL);
            return side;
        }

        // Everything but health and tier. In combat the opposing player carries the opponent's own tags.
        static Side Describe(GameState gs, Player player, List<Card> board, List<Card> hand)
        {
            var inPlay = gs.GetEntityMap().Values.Where(e => e.GetZone() == TAG_ZONE.PLAY && e.GetControllerSide() == player.GetSide()).ToList();
            var deity = GameUtils.TranslateDbIdToCardId(gs.GetGameEntity().GetTag(GAME_TAG.BACON_GLOBAL_OLD_GOD_DBID));
            return new Side
            {
                powers = inPlay.Where(e => e.IsHeroPower()).Select(e => e.GetCardId()).ToList(),
                trinkets = inPlay.Where(e => e.IsBattlegroundTrinket()).Select(e => e.GetCardId()).ToList(),
                deity = deity == null ? null : new Deity { card = deity, atk = player.GetTag(GAME_TAG.BACON_OLD_GOD_ATTACK), hp = player.GetTag(GAME_TAG.BACON_OLD_GOD_HEALTH) },
                gem_atk = player.GetTag(GAME_TAG.BACON_BLOODGEMBUFFATKVALUE),
                gem_hp = player.GetTag(GAME_TAG.BACON_BLOODGEMBUFFHEALTHVALUE),
                board = Units(board),
                hand = Units(hand),
            };
        }

        static List<Card> Cards<T>(Player.Side side) where T : Zone
        {
            var zone = ZoneMgr.Get()?.FindZoneOfType<T>(side);
            return zone == null ? new List<Card>() : zone.GetCards().Where(c => c != null && c.GetEntity() != null && c.GetEntity().IsMinion()).ToList();
        }

        static List<Card> Minions(Player.Side side) => Cards<ZonePlay>(side);

        static readonly (GAME_TAG tag, string name)[] Keywords =
        {
            (GAME_TAG.TAUNT, "TAUNT"), (GAME_TAG.DIVINE_SHIELD, "DIVINE_SHIELD"), (GAME_TAG.WINDFURY, "WINDFURY"), (GAME_TAG.MEGA_WINDFURY, "MEGA_WINDFURY"),
            (GAME_TAG.REBORN, "REBORN"), (GAME_TAG.VENOMOUS, "VENOMOUS"), (GAME_TAG.POISONOUS, "POISONOUS"), (GAME_TAG.STEALTH, "STEALTH"),
            (GAME_TAG.KEYWORD_RESILIENT, "RESILIENT"),
        };

        static List<Unit> Units(IEnumerable<Card> cards) => cards.Select(c => c.GetEntity()).Select(e => new Unit
        {
            card = e.GetCardId(),
            atk = e.GetATK(),
            hp = e.GetCurrentHealth(),
            tier = e.GetTechLevel(),
            kw = Keywords.Where(k => e.HasTag(k.tag)).Select(k => k.name).ToList(),
            enchants = e.GetEnchantments().Where(IsCardOnMinion).Select(x => x.GetCardId()).ToList(),
        }).ToList();

        // Magnetized cards and Dark Gifts; every other enchantment is already in the stats and keywords.
        static bool IsCardOnMinion(Entity e) =>
            e.HasTag(GAME_TAG.MAGNETIC) || e.GetEntityDef()?.HasTag(GAME_TAG.MAGNETIC) == true || (e.GetCardId() ?? "").StartsWith("BG36_MidGameEffect");

        // ---------- drawing ----------

        GUIStyle panel, badge;
        Texture2D dark;

        void OnGUI()
        {
            if (text == null || Event.current.type != EventType.Repaint) return;
            float scale = Screen.height / 1080f;
            if (dark == null)
            {
                dark = new Texture2D(1, 1);
                dark.SetPixel(0, 0, new Color(0f, 0f, 0f, 0.7f));
                dark.Apply();
            }
            int pad = Mathf.RoundToInt(10 * scale);
            panel ??= new GUIStyle(GUI.skin.box) { alignment = TextAnchor.UpperLeft, wordWrap = false };
            panel.normal.background = dark;
            panel.normal.textColor = Color.white;
            panel.fontSize = Mathf.RoundToInt(17 * scale);
            panel.padding = new RectOffset(pad, pad, pad, pad);
            var content = new GUIContent(text);
            var size = panel.CalcSize(content);
            GUI.Box(new Rect(Screen.width - size.x - 12 * scale, 12 * scale, size.x, size.y), content, panel);

            var cam = Camera.main;
            if (cam == null) return;
            badge ??= new GUIStyle(GUI.skin.box) { alignment = TextAnchor.MiddleCenter, fontStyle = FontStyle.Bold };
            badge.normal.background = dark;
            badge.normal.textColor = Color.yellow;
            badge.fontSize = Mathf.RoundToInt(28 * scale);
            float d = 42 * scale;
            foreach (var (card, place) in places)
            {
                if (card == null) continue;
                var p = cam.WorldToScreenPoint(card.transform.position);
                // above the card: GUI y runs down, screen y runs up
                if (p.z >= 0) GUI.Box(new Rect(p.x - d / 2, Screen.height - p.y - Screen.height * 0.12f - d / 2, d, d), place.ToString(), badge);
            }
        }
    }
}
