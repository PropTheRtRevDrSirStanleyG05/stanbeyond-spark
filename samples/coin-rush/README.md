# Coin Rush — 2D platformer (sample game)

Open `project.json` in the STANBEYOND Spark editor (File → Open Project), press
Play, and watch the hero and coins fall, land on the ground, and rest.
The hero starts in the air on purpose: the fall proves physics is live.

**What's in the scene**

- Ground + a floating platform (static boxes, friction 0.8).
- Hero (dynamic box, platformer behaviour, mass 1.5 kg).
- 3 coins (dynamic spheres, mass 0.2 kg) that drop and settle.
- Sun (directional light, shadows on).
- Events: `on_collision / is_visible / add_score` (+10 when Hero touches a
  coin) and `on_collision / is_visible / destroy_object` for the coin.

**Remix ideas**

- Move the platform (drag it in the 2D viewport) and re-run: the coins
  land somewhere new.
- Change a coin's `restitution` (bounce) to 0.8 in the inspector and watch
  it bounce instead of settling.
- Add a second level: duplicate the scene, move the ground, add more coins.
- Swap `sprites/hero.png` for an asset from the built-in asset library
  (Kenney Tiny Dungeon) and the hero changes art without touching code.
