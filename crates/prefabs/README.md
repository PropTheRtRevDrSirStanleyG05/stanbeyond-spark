# prefabs — reusable object templates (item 20)

Save any object as a reusable template; edit once, every copy
everywhere updates. Pure Rust, headless; depends only on
`engine-core` + serde/serde_json/thiserror (MIT/Apache only).

## Model

- `PrefabTemplate { id, name, description, template: GameObject, override_fields }`
  — the template is a serialised `GameObject`. `override_fields` is
  the schema: dotted paths the editor offers as per-instance
  overrides. Empty = every existing path is overridable.
- `PrefabInstance { id, template_id, name, overrides: HashMap<String, Value> }`
  — an instance is a REFERENCE (template id) plus overrides, not a copy.
- `PrefabStore { templates, instances }` — the whole prefab state of a
  project; serialises to JSON for the project file.

## Operations

| Call | Behaviour |
|---|---|
| `create_template(t)` | errors on a duplicate id |
| `instantiate(template_id, instance_id, name)` | registers the instance, returns the resolved live object |
| `resolve(instance_id)` | rebuilds the live object = template + overrides (instance id/name stamped on) |
| `set_override(instance_id, "physics.mass_kg", json!(2.5))` | path must exist on the template and be in the schema; value must match the field's type (checked by round-tripping through `GameObject`) |
| `clear_override(instance_id, path)` | instance follows the template for that property again |
| `overrides_of(instance_id)` | sorted list of what this copy differs on — what the inspector shows |
| `update_template(template_id, new_object)` | edits the template and returns the freshly resolved object of EVERY instance — the propagation step; the editor writes these back into the scene |
| `instances_of(template_id)` | sorted instance ids |
| `remove_instance(instance_id)` | template untouched |
| `delete_template(template_id)` | **REFUSED while instances exist** (`TemplateInUse`) — see below |

## Deletion policy (chosen, documented)

Deleting a template is refused while any instance exists; remove the
instances first, then the template deletes. Instances are never
silently orphaned: an orphan would keep rendering a template that no
longer exists, which is worse than a clear refusal.

## Override paths

Dotted JSON paths into the serialised `GameObject`, e.g.
`position.x`, `physics.mass_kg`, `material.base_colour.0`, `visible`.
Unknown paths and wrong-typed values are rejected at `set_override`
time, never invented.

## Editor seam (for the shell/editor worker)

- Prefab browser: `store.templates` (list) + `instances_of(id)`.
- "Save as prefab": `PrefabTemplate::new(id, name, object)` → `create_template`.
- Placing a prefab: `instantiate(...)` → put the returned `GameObject`
  in the scene; keep the `PrefabInstance` in the store.
- Editing a template (inspector on the template, not a copy):
  `update_template(...)` → write every returned `(id, GameObject)`
  back into the scene by id.
- Per-instance inspector: `overrides_of(id)` lists the differences;
  edits go through `set_override` / `clear_override`, then `resolve(id)`.
- Project save/load: `PrefabStore::to_json` / `from_json`. The scene
  keeps plain `GameObject`s; the store is the source of truth for
  which scene objects are prefab instances (match by id).

## Tests — 10, all passing (`cargo test` in this crate)

- Two instantiations reference the template (same asset, own ids).
- Editing the template updates both copies (mass + position).
- A per-instance override survives a template edit (mass stays 2.5
  while the template moves 1.0 → 4.0); the other copy follows the
  template; `overrides_of` lists exactly the one difference.
- `clear_override` makes an instance follow the template again.
- Delete refused with 1 instance (`TemplateInUse`), succeeds after
  the instance is removed; a second delete fails.
- Unknown override path and wrong-typed value rejected.
- Array-index path (`material.base_colour.0`) works.
- Duplicate template/instance ids and unknown templates error.
- Override schema restricts paths when set.
- Store JSON round-trips with overrides intact.
