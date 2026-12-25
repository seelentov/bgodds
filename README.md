# BgOdds

A Hearthstone Battlegrounds mod that shows your odds for the next fight and a better order for your minions.

- **In the Tavern:** win, tie and loss chances against your next opponent, average damage, and your chance of dying.
  The fight is simulated against the warband you last saw them with.
- **Better order:** if moving minions raises your odds, a number over each one shows its new place.
- **In combat:** the odds for the actual fight, with both warbands known.

The odds update as you buy, sell and move minions. Everything is calculated on your computer; there is no network access.
The mod only reads the game and draws on top of it. It never clicks or plays for you.

BgOdds is unofficial and is not affiliated with Blizzard Entertainment. Use mods at your own risk.

## Requirements

- macOS on Apple Silicon with Hearthstone in `/Applications/Hearthstone`. Windows is untested.
- [BepInEx 5](https://github.com/BepInEx/BepInEx) already loading into Hearthstone.
  The [HSKeys instructions](https://github.com/seelentov/hs-bg-keys#installation) cover the setup.
- To build: [Rust](https://rustup.rs) 1.98 or newer and the [.NET SDK](https://dotnet.microsoft.com/download) 8 or newer.

## Install

```sh
git clone https://github.com/seelentov/bgodds.git
cd bgodds
cargo build --release
dotnet build -c Release mod

plugin=/Applications/Hearthstone/BepInEx/plugins/BgOdds
mkdir -p "$plugin"
cp target/release/bgodds mod/bin/Release/net472/BgOdds.dll "$plugin"
```

Both files must be in the same folder. If Hearthstone is installed elsewhere, add `-p:HSDir=/path/to/Hearthstone` to the
`dotnet` command and change `plugin`.

## Run

1. Start the game with BepInEx, as you do for any other mod.
2. Play solo Battlegrounds. The panel appears in the top-right corner. It shows no odds until
   you have fought your next opponent at least once.

If the panel does not appear, look for `BgOdds` in `/Applications/Hearthstone/BepInEx/LogOutput.log`.

To uninstall, delete the `BepInEx/plugins/BgOdds` folder.

## How it works

`BgOdds.dll` reads both warbands from the game client and sends them as one line of JSON to `bgodds`, a Rust program
running in the background. The fights are simulated by the [AutoTavern](https://github.com/MCG-NJU/AutoTavern) engine, in
its [community version for patch 37.2.2](https://github.com/LIMITEDRUSH/AutoTavern/tree/patch-37.2.2).

- Current odds come from 5,000 simulated fights.
- The order search tries every order with a few fights, then replays the best ones with more. With seven minions that is
  5,040 orders and takes about two seconds on an A18 Pro.
- A new order is suggested only if it gains at least two points of win chance (a tie counts as half) minus death chance.

## Limits

- Your next opponent has probably improved their warband since you last saw it, so the Tavern odds tend to be too good. The
  panel shows how old the information is and gives no odds when it is more than four turns old.
- Some effects are not visible to the mod: bonuses that apply to minions summoned during combat, counters on cards that
  improve over time, quests, secrets, and your opponent's hand. The Deity and Blood Gem bonuses are included.
- An opponent's hidden hand can turn a sure win into a loss: Diremuck Forager, for example, summons a Murloc from it.
- Cards the engine does not know fight with their stats and keywords only. The panel lists them as "Not simulated".
- Battlegrounds Duos is not supported.
- After a game patch the odds can be wrong until the engine is updated.

## Check the odds yourself

Fights are saved to `BepInEx/plugins/BgOdds/fights.jsonl` with the prediction and the real result, except fights against a
dead player's ghost and the last fight of a game. To simulate saved fights again:

```sh
jq -c .request fights.jsonl | target/release/bgodds
```

If a fight went differently than the odds allowed (for example, a loss at 100% to win), please open an issue with its line.

## Development

```sh
cargo test --release
```

`src/main.rs` is the calculator, `mod/Plugin.cs` reads the game and draws the panel, and `mod/Calculator.cs` connects the
two.

## License

[MIT](LICENSE)
