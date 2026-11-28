# Asset Library — licences

Every asset in the catalogue is **CC0 1.0 Universal (Public Domain
Dedication)** — free for personal and commercial use, no attribution
required, modification and redistribution allowed.

- CC0 deed: https://creativecommons.org/publicdomain/zero/1.0/
- Catalogue verified live: **2026-11-28** (each listing page fetched
  with curl, licence line read on the live page; Poly Pizza direct
  GLB URLs extracted from the same pages).

## Kenney — https://kenney.nl/assets

All Kenney packs are CC0 (site-wide licence; each page states
"Creative Commons CC0"). Download is one click on the pack page
(no account); the file comes from a signed link, so the library
records these as page-only and opens the page instead of fetching
headlessly.

| Entry | Source page |
|---|---|
| Tiny Dungeon | https://kenney.nl/assets/tiny-dungeon |
| Platformer Art Deluxe | https://kenney.nl/assets/platformer-art-deluxe |
| Blaster Kit | https://kenney.nl/assets/blaster-kit |
| Tiny Town | https://kenney.nl/assets/tiny-town |
| Scribble Dungeons | https://kenney.nl/assets/scribble-dungeons |

## Quaternius — https://quaternius.com/

All Quaternius packs are CC0 (site-wide; each pack page states CC0).
Pack zips come from a button on the pack page, so these are page-only
entries too.

| Entry | Source page |
|---|---|
| Ultimate Nature Pack | https://quaternius.com/packs/ultimatenature.html |
| RPG Character Pack | https://quaternius.com/packs/rpgcharacters.html |
| Modular Sci-Fi Megakit | https://quaternius.com/packs/modularscifimegakit.html |
| Platformer Game Kit | https://quaternius.com/packs/ultimateplatformer.html |

Note: the Modular Sci-Fi Megakit free CC0 tier is 60–70% of the pack;
the remaining pieces are a paid tier and are NOT covered by this entry.

Rejected during verification (deliberately absent): Quaternius
Ultimate Vehicles (`quaternius.com/packs/ultimatevehicles.html`)
returned HTTP 404 on 2026-11-28 — the page no longer exists under
that URL, so it is not listed.

## Poly Pizza — https://poly.pizza/

Poly Pizza is **per-model** CC0 or CC-BY — never assume a model is
CC0. Only models whose own page states CC0 are listed; CC-BY models
are excluded. Each model below has a direct GLB file URL (verified
on the model page) and downloads headlessly.

| Entry | Model page (licence read here) | Direct GLB |
|---|---|---|
| Desk (Quaternius) | https://poly.pizza/m/V86Go2rlnq | https://static.poly.pizza/91c2bf8d-0876-4801-abd3-8dd5d017ecbd.glb |
| Computer (Quaternius) | https://poly.pizza/m/emxvTSMKnt | https://static.poly.pizza/44246bf0-aec9-494c-b4b0-47da40dfc40d.glb |
| Book (Alperen) | https://poly.pizza/m/JjaLifEZON | https://static.poly.pizza/d93ff668-d9a3-42f9-b4f9-8124641f9b98.glb |
| Adventurer (Quaternius) | https://poly.pizza/m/5EGWBMpuXq | https://static.poly.pizza/bbe369ee-a686-42c7-adad-14356f5f2f15.glb |

The Desk GLB (135,916 bytes) is also shipped as the crate's test
fixture (`tests/fixtures/desk.glb`) — it is CC0, so redistributing
it in the repo is allowed.

## Re-verification

Licences can change. Before any public release, re-fetch each
`source_url` above and confirm the CC0 line is still there. If a
page stops saying CC0, remove the entry — do not keep it on an old
verification.
