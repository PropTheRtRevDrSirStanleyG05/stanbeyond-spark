#!/usr/bin/env python3
"""Reproduce the naga-legalization patches for the 8 vendored FSR 3
SPIR-V passes that wgpu 30 / naga 30 rejects but that CAN be fixed by a
word-level SPIR-V patch (see the diagnosis report
`framegen-naga-diagnosis-2026-12-05.md` and
`vendor/fidelityfx/spv-patched/README.md`).

The vendored originals in `vendor/fidelityfx/spv/` are NEVER modified:
this script reads them and writes patched copies to
`vendor/fidelityfx/spv-patched/` (or `--out-dir`). The renderer crate's
`build.rs` re-runs this script at build time and uses the regenerated
bytes, falling back to the checked-in patched copies when python3 is
unavailable.

Patches (one recipe per pass, applied in order):
  * format-less storage writes (3 passes): set a concrete ImageFormat
    (Rgba32f) on the Unknown-format storage image used as `rw_output`,
    and drop the StorageImageWriteWithoutFormat /
    StorageImageReadWithoutFormat capability declarations. The host
    must then create that texture as R32G32B32A32_SFLOAT (16 B/px).
  * `ffx_frameinterpolation_inpainting_pass` additionally rewrites its
    `-inf` float constant (`0xFF800000`) to `-FLT_MAX`
    (`0xFF7FFFFF`): naga's validator rejects ALL infinite float
    literals. Semantic caveat: `0 * -inf = NaN` vs `0 * -FLT_MAX =
    -0`; the value is used as a min/max-style mask sentinel, so the
    two agree on finite inputs, but this needs numerical A/B
    validation against the original (via passthrough) before it
    counts as correct.
  * `ffx_frameinterpolation_setup_pass`: drop the `Coherent`
    decoration on `rw_counters`. (Requesting the device feature
    MEMORY_DECORATION_COHERENT would also accept the original; the
    patched copy loads without the feature. The decoration's
    cross-workgroup visibility guarantee is replaced by the
    inter-dispatch barriers wgpu inserts between compute passes.)
  * wave quad (3 passes): delete the `OpCapability
    GroupNonUniformQuad` declaration and ALL `Coherent` decorations.
    naga 30's IR has the quad ops; only the capability declaration is
    rejected under wgpu's strict capabilities, and naga's SPIR-V
    backend re-emits the capability for the shader actually handed to
    Vulkan. Caveat: the patched file itself FAILS `spirv-val`
    (the quad instructions genuinely require the capability) — that
    is expected and harmless in the wgpu pipeline, which is why the
    patches are applied at build time rather than vendored as
    hand-edited sources. Requires the device feature SUBGROUP.
  * subgroup elect (1 pass): replace each `OpGroupNonUniformElect`
    with `(SubgroupInvocationId == 0)` — a new `SubgroupLocalInvocationId`
    builtin input variable is added to the entry-point interface.
    Semantic caveat: Elect is true for the lowest-ID *active*
    invocation; lane 0 may be inactive under divergent control flow.
    In this pass both uses guard uniform control flow, so the two are
    equivalent in practice; this also needs numerical A/B validation.
    Requires the device feature SUBGROUP.

The other 11 rejected passes (image atomics) CANNOT be fixed by any
patch — naga has no Image storage class — and are loaded via
`Device::create_shader_module_passthrough` instead (see
`crates/renderer/src/frame_gen.rs`).

Usage:
    patch_fsr3_spv.py [--out-dir DIR]
Defaults: read from vendor/fidelityfx/spv/, write to
vendor/fidelityfx/spv-patched/ (paths resolved relative to the
workspace root, i.e. two levels up from this script's directory...
actually relative to the script's own ../../.. layout: this script
lives at <workspace>/vendor/fidelityfx/tools/, so the workspace root
is ../../.. from here and vendor dir is ../..).

Each patch op must match at least one instruction, otherwise the
script exits non-zero — a silently-missed patch is a bug, not a
no-op. The script prints a per-pass report of exactly what changed.
"""
import struct
import sys
from pathlib import Path

# ---------------------------------------------------------------------------
# SPIR-V constants
# ---------------------------------------------------------------------------
OP_CAPABILITY = 17
OP_ENTRY_POINT = 15
OP_NAME = 5
OP_DECORATE = 71
OP_TYPE_FLOAT = 22
OP_TYPE_INT = 21
OP_TYPE_VECTOR = 23
OP_TYPE_IMAGE = 25
OP_TYPE_POINTER = 32
OP_VARIABLE = 59
OP_LOAD = 61
OP_CONSTANT = 43
OP_I_EQUAL = 170
OP_GROUP_NON_UNIFORM_ELECT = 333
OP_FUNCTION = 54

CAPS = {
    "GroupNonUniformQuad": 68,
    "StorageImageWriteWithoutFormat": 56,
    "StorageImageReadWithoutFormat": 55,
}
DECORS = {"Coherent": 23, "Volatile": 21, "NonWritable": 24, "NonReadable": 25}
FMTS = {"R32f": 3, "Rg32f": 6, "Rgba32f": 1, "R32ui": 33, "Rgba32ui": 30,
        "R32i": 24, "Rgba32i": 21, "R16f": 9, "Rgba16f": 2, "Rgba8": 4}
BUILTIN_SUBGROUP_LOCAL_INV_ID = 41  # BuiltIn::SubgroupLocalInvocationId

# -inf (0xFF800000) -> -FLT_MAX (0xFF7FFFFF)
NEG_INF_BITS = 0xFF800000
NEG_FLT_MAX_BITS = 0xFF7FFFFF

# ---------------------------------------------------------------------------
# Patch recipes: pass name -> list of ops.
#   drop-cap:<Capability>
#   drop-decor:<VarName>:<Decor>
#   drop-decor-all:<Decor>
#   set-img-fmt-by-name:<VarName>:<Format>  (the OpTypeImage used by that
#                                            variable's storage-image type)
#   replace-inf                            (float -inf constants -> -FLT_MAX)
#   elect                                  (Elect -> SubgroupInvocationId==0)
# ---------------------------------------------------------------------------
PATCHES = {
    # StorageImageWriteWithoutFormat (3) — rw_output -> Rgba32f.
    "ffx_frameinterpolation_inpainting_pass": [
        "set-img-fmt-by-name:rw_output:Rgba32f",
        "drop-cap:StorageImageWriteWithoutFormat",
        "drop-cap:StorageImageReadWithoutFormat",
        "replace-inf",
    ],
    "ffx_frameinterpolation_pass": [
        "set-img-fmt-by-name:rw_output:Rgba32f",
        "drop-cap:StorageImageWriteWithoutFormat",
        "drop-cap:StorageImageReadWithoutFormat",
    ],
    "ffx_fsr2_tcr_autogen_pass": [
        # No `rw_output` here: the two Unknown-format storage images
        # are the previous-colour outputs (both share OpTypeImage %22).
        "set-img-fmt-by-name:rw_output_prev_color_pre_alpha:Rgba32f",
        "set-img-fmt-by-name:rw_output_prev_color_post_alpha:Rgba32f",
        "drop-cap:StorageImageWriteWithoutFormat",
        "drop-cap:StorageImageReadWithoutFormat",
    ],
    # @coherent counters (1).
    "ffx_frameinterpolation_setup_pass": [
        "drop-decor:rw_counters:Coherent",
    ],
    # GroupNonUniformQuad (3 of 6; the other 3 are blocked by image
    # atomics and go through passthrough instead).
    "ffx_frameinterpolation_compute_inpainting_pyramid_pass": [
        "drop-cap:GroupNonUniformQuad",
        "drop-decor-all:Coherent",
    ],
    "ffx_frameinterpolation_compute_game_vector_field_inpainting_pyramid_pass": [
        "drop-cap:GroupNonUniformQuad",
        "drop-decor-all:Coherent",
    ],
    "ffx_opticalflow_compute_luminance_pyramid_pass": [
        "drop-cap:GroupNonUniformQuad",
        "drop-decor-all:Coherent",
    ],
    # GroupNonUniformElect (1).
    "ffx_opticalflow_compute_optical_flow_advanced_pass_v5": [
        "elect",
    ],
}


def parse_words(data):
    assert len(data) % 4 == 0
    return list(struct.unpack(f"<{len(data)//4}I", data))


def decode_string(words, str_start, end):
    bs = b"".join(struct.pack("<I", w) for w in words[str_start:end])
    return bs.split(b"\x00")[0].decode("utf-8", "replace")


def iter_insts(words):
    """Yield (start_word_index, opcode, word_count, operands)."""
    i = 5
    while i < len(words):
        w0 = words[i]
        wc = w0 >> 16
        op = w0 & 0xFFFF
        assert wc >= 1, f"bad word count {wc} at {i}"
        yield i, wc, op, words[i + 1:i + wc]
        i += wc


def collect_meta(words):
    """Names, float/int/vector types, variable pointer targets."""
    names = {}
    type_info = {}   # id -> ('float'|'int'|'uint', bits) | ('vector', comp_ty, n)
    var_type = {}    # var id -> pointer type id
    ptr_target = {}  # pointer type id -> pointee type id
    for (start, wc, op, _ops) in iter_insts(words):
        w = words[start:start + wc]
        if op == OP_NAME and wc >= 2:
            names[w[1]] = decode_string(words, start + 2, start + wc)
        elif op == OP_TYPE_FLOAT and wc == 3:
            type_info[w[1]] = ("float", w[2])
        elif op == OP_TYPE_INT and wc == 4:
            type_info[w[1]] = ("uint" if w[3] == 0 else "int", w[2])
        elif op == OP_TYPE_VECTOR and wc == 4:
            type_info[w[1]] = ("vector", w[2], w[3])
        elif op == OP_TYPE_POINTER and wc >= 4:
            ptr_target[w[1]] = w[3]
        elif op == OP_VARIABLE and wc >= 4:
            var_type[w[2]] = w[1]
    return names, type_info, var_type, ptr_target


def patch_file(inp, outp, ops):
    words = parse_words(Path(inp).read_bytes())
    names, type_info, var_type, ptr_target = collect_meta(words)
    report = []

    # Resolve set-img-fmt-by-name targets: variable -> its OpTypeImage id.
    fmt_by_image_type = {}
    for spec in ops:
        if spec.startswith("set-img-fmt-by-name:"):
            _, var, fmt = spec.split(":")
            var_ids = [vid for vid, n in names.items() if n == var]
            assert var_ids, f"{inp}: no variable named {var}"
            for vid in var_ids:
                img_ty = ptr_target.get(var_type.get(vid))
                assert img_ty is not None, f"{inp}: {var} has no pointer target"
                fmt_by_image_type[img_ty] = FMTS[fmt]
                report.append(f"  image type %{img_ty} (var {var}) -> {fmt}")

    # Elect rewrite needs ids collected first (see elect_patch below).
    do_elect = "elect" in ops
    do_inf = "replace-inf" in ops

    drop_caps = set()
    drop_decors = []  # (target_name or None, decor value)
    for spec in ops:
        if spec.startswith("drop-cap:"):
            drop_caps.add(CAPS[spec.split(":", 1)[1]])
        elif spec.startswith("drop-decor:"):
            _, var, dec = spec.split(":")
            drop_decors.append((var, DECORS[dec]))
        elif spec.startswith("drop-decor-all:"):
            drop_decors.append((None, DECORS[spec.split(":", 1)[1]]))

    # ---- Elect rewrite preparation (mirrors the standalone elect patch) ----
    elect_ctx = None
    if do_elect:
        insts = list(iter_insts(words))
        uint_ty = uint_0 = bool_ty = ptr_input_uint = None
        entry_idx = first_function_idx = last_decorate_end = None
        for (start, wc, op, _o) in insts:
            w = words[start:start + wc]
            if op == OP_ENTRY_POINT and entry_idx is None:
                entry_idx = start
            if op == OP_FUNCTION:
                first_function_idx = start
                break
            if op == OP_DECORATE:
                last_decorate_end = start + wc
            if op == OP_TYPE_INT and len(w) >= 4 and w[3] == 0 and w[2] == 32:
                uint_ty = w[1]
            if op == OP_CONSTANT and w[1] == uint_ty and len(w) >= 4 and w[3] == 0:
                uint_0 = w[2]
            if op == 20:  # OpTypeBool
                bool_ty = w[1]
            if op == OP_TYPE_POINTER and len(w) >= 4 and w[2] == 1 and w[3] == uint_ty:
                ptr_input_uint = w[1]
        assert uint_ty and uint_0 is not None and bool_ty and ptr_input_uint, \
            f"{inp}: elect patch missing ids"
        assert entry_idx is not None and first_function_idx is not None
        n_elect = sum(1 for (_, _, op, _o) in insts if op == OP_GROUP_NON_UNIFORM_ELECT)
        assert n_elect > 0, f"{inp}: elect patch found no OpGroupNonUniformElect"
        elect_ctx = {
            "uint_ty": uint_ty, "uint_0": uint_0, "bool_ty": bool_ty,
            "ptr_input_uint": ptr_input_uint, "entry_idx": entry_idx,
            "first_function_idx": first_function_idx,
            "last_decorate_end": last_decorate_end, "n_elect": n_elect,
        }

    # ---- Main rewrite loop ----
    bound = words[3]
    new_var = bound
    next_id = bound + 1
    if do_elect:
        words[3] = bound + 1 + elect_ctx["n_elect"]

    out = words[:5]
    n_cap = n_decor = n_fmt = n_inf = n_elect = 0
    for (start, wc, op, _o) in iter_insts(words):
        w = words[start:start + wc]
        inst = w
        drop = False
        if op == OP_CAPABILITY and len(w) >= 2 and w[1] in drop_caps:
            drop = True
            n_cap += 1
        elif op == OP_DECORATE and len(w) >= 3:
            for (tname, dec) in drop_decors:
                if w[2] == dec and (tname is None or names.get(w[1]) == tname):
                    drop = True
                    n_decor += 1
                    break
        elif op == OP_TYPE_IMAGE and len(w) >= 9:
            if w[1] in fmt_by_image_type and w[8] == 0:
                inst = list(w)
                inst[8] = fmt_by_image_type[w[1]]
                n_fmt += 1
        elif do_inf and op == OP_CONSTANT and len(w) >= 4:
            # OpConstant: result type, result id, literal words. Only
            # rewrite 32-bit float literals equal to -inf.
            t = type_info.get(w[1])
            if t is not None and t[0] == "float" and t[1] == 32 and w[3] == NEG_INF_BITS:
                inst = list(w)
                inst[3] = NEG_FLT_MAX_BITS
                n_inf += 1
        if drop:
            continue
        # Elect-specific insertions (keyed on instruction position).
        if do_elect:
            if start == elect_ctx["entry_idx"]:
                new_w = list(w) + [new_var]
                new_w[0] = ((wc + 1) << 16) | op
                out.extend(new_w)
                continue
            if op == OP_DECORATE and start + wc == elect_ctx["last_decorate_end"]:
                out.extend(w)
                out.extend([((4) << 16) | OP_DECORATE, new_var, 11,
                            BUILTIN_SUBGROUP_LOCAL_INV_ID])
                continue
            if start == elect_ctx["first_function_idx"]:
                out.extend([((4) << 16) | OP_VARIABLE,
                            elect_ctx["ptr_input_uint"], new_var, 1])
                out.extend(w)
                continue
            if op == OP_GROUP_NON_UNIFORM_ELECT:
                result_ty, result_id = w[1], w[2]
                assert result_ty == elect_ctx["bool_ty"]
                new_load = next_id
                next_id += 1
                out.extend([((4) << 16) | OP_LOAD,
                            elect_ctx["uint_ty"], new_load, new_var])
                out.extend([((5) << 16) | OP_I_EQUAL,
                            result_ty, result_id, new_load, elect_ctx["uint_0"]])
                n_elect += 1
                continue
        out.extend(inst)

    # Every requested op must have matched something.
    for spec in ops:
        if spec.startswith("drop-cap:") and n_cap == 0:
            raise SystemExit(f"{inp}: drop-cap {spec} matched nothing")
        if spec.startswith("drop-decor") and n_decor == 0:
            raise SystemExit(f"{inp}: {spec} matched nothing")
        if spec.startswith("set-img-fmt-by-name") and n_fmt == 0:
            raise SystemExit(f"{inp}: {spec} matched nothing")
        if spec == "replace-inf" and n_inf == 0:
            raise SystemExit(f"{inp}: replace-inf matched nothing")
        if spec == "elect" and n_elect == 0:
            raise SystemExit(f"{inp}: elect matched nothing")

    Path(outp).write_bytes(struct.pack(f"<{len(out)}I", *out))
    summary = (f"{Path(inp).name}: dropped {n_cap} cap(s), {n_decor} decor(s), "
               f"set {n_fmt} image format(s), rewrote {n_inf} -inf constant(s), "
               f"replaced {n_elect} Elect(s)")
    print(summary)
    for line in report:
        print(line)
    return summary


def main():
    import argparse
    ap = argparse.ArgumentParser()
    ap.add_argument("--out-dir", default=None)
    args = ap.parse_args()
    here = Path(__file__).resolve().parent
    vendor = here.parent  # vendor/fidelityfx/
    src_dir = vendor / "spv"
    out_dir = Path(args.out_dir) if args.out_dir else vendor / "spv-patched"
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, ops in PATCHES.items():
        patch_file(src_dir / f"{name}.spv", out_dir / f"{name}.spv", ops)
    print(f"wrote {len(PATCHES)} patched passes to {out_dir}")


if __name__ == "__main__":
    main()
