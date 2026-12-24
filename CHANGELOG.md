# Changelog

## v0.2.0 — 2026-12-24
- UI redesign: larger fonts, rule-based TL;DR and verdict cards at the top,
  three stat columns by default with a Details toggle for the rest.

## v0.1.1 — 2026-12-24
- Fix all players showing "not found": resolve names with one exact-match
  batch `account/list` call instead of parallel prefix searches (rate-limited).
- API retries with backoff; API errors surfaced in the page header.

## v0.1.0 — 2026-12-24
- First release: battle-start lineup table from `tempArenaInfo.json`,
  WG public API stats, DD dependability rating, second-monitor web UI.
