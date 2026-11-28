# Asteroid Alley — top-down shooter (sample game)

Open `project.json` in the STANBEYOND Spark editor (File → Open Project) and
press Play. Nothing falls — this is top-down, so every object has
`gravity_scale: 0` and the physics world holds positions instead of
dropping them. That is the point of the sample: it proves the top-down
configuration works.

**What's in the scene**

- Ship (dynamic box, top-down movement behaviour, gravity 0).
- 3 asteroids (dynamic spheres, mass 3 kg, gravity 0).
- Bullet (small dynamic sphere, gravity 0).
- Events: `on_collision / is_visible / destroy_object` (Bullet hits an
  asteroid) and `on_collision / is_visible / add_score` (+25 per hit).

**Remix ideas**

- Give an asteroid a push: set its position slightly overlapping the
  bullet and re-run — the collision event fires.
- Add more asteroids (duplicate one in the editor) and spread them out.
- Turn gravity back on for one asteroid (`gravity_scale: 1`) and watch
  it sink while the others stay put — a quick way to see what the
  top-down setting actually does.
- Swap the ship sprite for a Poly Pizza model via the asset library.
