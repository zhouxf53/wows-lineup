# wows-lineup

Minimal battle-start lineup stats for World of Warships, built after a code
review of potato-radar: same core idea (who is on each team, how good are
they), none of the telemetry/upload/closed-source parts.

## What it does

- Watches `tempArenaInfo.json` in your game folder (`replays\` or `profile\`) —
  the roster file the client itself writes when a battle starts.
- Looks up all 24 players on the official WG public API
  (`api.worldofwarships.com` for NA): account battles/WR/avg damage,
  ship-specific battles/WR/avg damage, clan tags, hidden profiles marked.
- Destroyers get a **dependability rating** (0–100 + grade), because in a
  support ship you need to know whether your DD will still be alive and
  useful late:
  - ship win rate, Bayesian-shrunk toward 50% — 30%
  - survival rate — 20%
  - average XP vs tier baseline (cap/spotting/objective proxy) — 20%
  - K/D — 15%
  - experience (log battles) — 15%
  - blended with the player's all-DD class record when the ship sample is
    small (weight = ship battles / (ship battles + 50))
  - grades: ≥70 Dependable, 55–69 Solid, 45–54 Coin-flip, <45 Liability;
    flags for "dies early", "new to ship", "loses in this ship",
    "late-game anchor". Hover a badge for the component breakdown.
- Serves the table at http://127.0.0.1:8931 — put the browser window on your
  second monitor; it refreshes itself when a new battle starts.

## What it does not do

No telemetry, no uploads, no author server, no game-memory access, no mods,
no overlay injection, no auto-update. The only outbound traffic is to the WG
public API. The local server binds 127.0.0.1 only.

## Setup

1. Enable replays in WoWS settings (the roster file only exists then).
2. Run `wows-lineup.exe`. A browser tab opens.
3. First run: paste your free Wargaming application ID
   (https://developers.wargaming.net/applications/), confirm the game folder
   and region. Saved to `config.json` beside the exe.
4. Queue a battle; the table fills in at battle start.

Files beside the exe: `config.json`, `ships-cache.json` (ship encyclopedia,
refreshed weekly), `account-cache.json` (name → account ID).

## Build

```
cargo build --release            # native
cargo xwin build --release --target x86_64-pc-windows-msvc   # Windows exe from Linux
```

Options: `--arena-file PATH` (load a saved tempArenaInfo.json once, for
testing), `--no-open` (don't open a browser tab). Env overrides:
`WOWS_APP_ID`, `WOWS_GAME_DIR`, `HTTPS_PROXY`.
