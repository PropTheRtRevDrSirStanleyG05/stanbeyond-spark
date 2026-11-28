# Grove Explorer — 3D adventure (sample game)

Open `project.json` in the STANBEYOND Spark editor (File → Open Project) and
press Play. The hero drops onto the grove floor and comes to rest next
to the oak tree and the rock.

**What's in the scene**

- Ground (static 20×1×20 box, top at y = 0).
- Hero (dynamic capsule, drops from y = 3 and rests on the ground).
- Oak Tree (static, mesh collider) and Rock (static sphere).
- Sun (directional light, shadows on).
- Events: `on_collision / is_visible / add_score` (+5 on Hero–Rock touch)
  and `on_start / always / play_sound`.

**Remix ideas**

- Raise the hero's start height and watch the fall take longer; lower it
  to start already standing.
- Make the rock dynamic (uncheck "static" in the inspector): it rolls
  when the hero bumps it.
- Add a second tree from the asset library (Quaternius Ultimate Nature
  Pack) and place it with the 3D viewport.
- Change the Sun's intensity or switch it to a Point light and see the
  automatic lighting dispatch pick a different shader path.
