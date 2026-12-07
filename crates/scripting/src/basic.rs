//! STANBEYOND Basic — a small BlitzBasic (Blitz3D-style) *inspired* dialect.
//!
//! This is NOT a clone of BlitzBasic. It is a deliberately small,
//! original dialect that transpiles to Lua (pure string -> string) so it
//! can run on the mlua engine underneath. Keywords are case-insensitive,
//! like BlitzBasic; identifiers and string literals keep their case.
//!
//! The complete language reference is `crates/scripting/
//! STANBEYOND-BASIC.md` (exposed to other crates as
//! [`crate::basic_reference`]). The reference matches EXACTLY what this
//! transpiler supports — every ```basic example in it is tested
//! end-to-end (transpile + run through the engine).
//!
//! Supported statements:
//! ```text
//! REM comment                  ; also: a line starting with `;`
//! PRINT "text"                 PRINT "Score: "; score
//! LET x = 5                    x = 5
//! TRUE / FALSE                 (boolean literals, any expression)
//! IF x = 5 THEN ... ELSEIF ... ELSE ... ENDIF
//! FOR i = 1 TO 10 [STEP 2] ... NEXT
//! WHILE x < 10 ... WEND
//! FUNCTION add(a, b) ... RETURN a + b ... ENDFUNCTION
//! CREATE SPRITE "name"[, "asset", x, y[, z]]
//! CREATE MODEL "name"[, "asset", x, y, z]
//! CREATE BOX "name"[, x, y, z]
//! CREATE LIGHT "name"[, TYPE, intensity]
//! CREATE CAMERA "name"         CREATE TEXT "name"
//! MOVE obj, x, y[, z]          (obj = variable id or "Name")
//! DRAW RECT x,y,w,h,r,g,b,a    DRAW CIRCLE x,y,radius,r,g,b,a
//! DRAW LINE x1,y1,x2,y2,width,r,g,b,a
//! DRAW BEZIER x0,y0,c1x,c1y,c2x,c2y,x3,y3,width,r,g,b,a
//! SET obj, "key", value
//! SET PHYSICS obj, "mass", 2.0    (also: mass, friction, bounce,
//!                                  gravity, static, enabled, ccd, shape)
//! SET LIGHT obj, "range", 10      (light_type, intensity, range,
//!                                  angle, shadows, colour)
//! SET MATERIAL obj, "metallic", 0.9  (roughness, emissive, base_colour)
//! SET QUALITY AUTO | RASTER | RAYTRACED | PATHTRACING
//! DESTROY obj
//! IMPORT GLB "path"[, "name"]
//! ON START | ON COLLISION "a", "b" | ON KEY "Space" | ON CLICK "obj"
//!   | EVERY FRAME
//!   IF VISIBLE "obj" THEN | IF SCORE > n THEN | IF ALWAYS THEN
//!     ADD SCORE n
//!     PLAY SOUND "name"
//!     MOVE "obj", x, y
//!     DESTROY "obj"
//!     SET "obj", "key", value
//!   ENDIF
//! ENDON
//! BIND "action", "input"       BIND ADD "action", "input"
//! UNBIND "action"
//! RESET CONTROLS               LIST CONTROLS
//! STOP                         END
//! ```
//!
//! Conditions translate Basic operators to Lua: `=` -> `==`,
//! `<>` -> `~=`, `AND`/`OR`/`NOT` -> `and`/`or`/`not`.
//! In `PRINT`, `;` separates items (BlitzBasic-style). On any other
//! line, `;` outside a string starts a comment.
//!
//! Objects are referenced by name (`"Player"`) or by an id variable
//! (`LET hero = CREATE SPRITE "hero"` then `MOVE hero, 10, 20`); the
//! engine resolves ids first, then names.

use std::fmt;

/// Error from the transpiler, always with the offending line number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for BasicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Basic error on line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for BasicError {}

/// One event-row action collected inside an `ON ... ENDON` block.
#[derive(Debug, Clone, PartialEq)]
struct EventAction {
    /// 1-based Basic source line for debugger/source mapping.
    line: usize,
    action: String,
    target: Option<String>,
    arg: Option<String>,
}

/// Context of an open `ON ... ENDON` block. Rows are emitted as
/// `add_event_row(...)` calls when `ENDON` is reached.
#[derive(Debug, Clone, PartialEq)]
struct EventCtx {
    when: String,
    when_arg: Option<String>,
    /// Defaults to `"always"`; an `IF` inside the block overrides it.
    condition: String,
    condition_arg: Option<String>,
    actions: Vec<EventAction>,
}

impl EventCtx {
    fn new(when: &str, when_arg: Option<String>) -> Self {
        Self {
            when: when.to_string(),
            when_arg,
            condition: "always".to_string(),
            condition_arg: None,
            actions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    If,
    For,
    While,
    Function,
    Event(EventCtx),
    /// The `IF ... THEN` inside an `ON` block (an event condition,
    /// not a Lua `if`). Always directly above its `Event`.
    EventIf,
}

/// Transpile STANBEYOND Basic source to Lua source.
///
/// Pure string -> string. Returns `Err(BasicError)` on unmatched
/// blocks or malformed statements.
pub fn transpile(source: &str) -> Result<String, BasicError> {
    let mut out: Vec<String> = Vec::new();
    let mut stack: Vec<Block> = Vec::new();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        // Full-line `;` comment (BlitzBasic style).
        if line.starts_with(';') {
            out.push(format!("{}--{}", indent(stack.len()), &line[1..]));
            continue;
        }

        let (keyword, rest) = split_keyword(line);
        let kw = keyword.to_ascii_uppercase();

        // REM comments keep their text verbatim (no TRUE/FALSE rewrite).
        if kw == "REM" {
            out.push(format!("{}--{}", indent(stack.len()), rest.trim()));
            continue;
        }

        // Everything else: TRUE/FALSE -> true/false outside strings,
        // then dispatch on the (case-insensitive) keyword.
        let line = translate_booleans(line);
        let (keyword, rest) = split_keyword(&line);
        let kw = keyword.to_ascii_uppercase();

        // Reserve one generated line for every event-block source line.
        // Event actions are filled with their registration calls at ENDON.
        if in_event(&stack) {
            out.push("--".to_string());
        }
        // Inside an ON block only event syntax is allowed.
        if in_event(&stack) {
            match kw.as_str() {
                "IF" | "ENDIF" | "ENDON" | "ADD" | "PLAY" | "DESTROY" | "MOVE" | "SET" => {}
                _ => {
                    return Err(BasicError {
                        line: line_no,
                        message: format!(
                            "`{}` is not allowed inside an ON event block \
                             (only IF ... ENDIF with ADD SCORE, PLAY SOUND, \
                             MOVE, DESTROY, SET)",
                            keyword
                        ),
                    });
                }
            }
        }

        match kw.as_str() {
            "PRINT" => {
                out.push(format!(
                    "{}print({})",
                    indent(stack.len()),
                    print_args(&rest)
                ));
            }
            "LET" => {
                out.push(format!(
                    "{}{}",
                    indent(stack.len()),
                    translate_assignment(&rest, line_no)?
                ));
            }
            "IF" => {
                if in_event(&stack) {
                    if matches!(stack.last(), Some(Block::EventIf)) {
                        return Err(BasicError {
                            line: line_no,
                            message: "nested IF inside an ON event block is not supported (one condition per block)".to_string(),
                        });
                    }
                    let header = strip_inline_comment(rest.trim());
                    let cond = strip_trailing_then(header.trim());
                    let (condition, arg) = translate_event_condition(cond, line_no)?;
                    let ctx = event_ctx(&mut stack).ok_or_else(|| BasicError {
                        line: line_no,
                        message: "IF inside an ON block without an ON".to_string(),
                    })?;
                    ctx.condition = condition;
                    ctx.condition_arg = arg;
                    stack.push(Block::EventIf);
                } else {
                    // `IF cond THEN` — strip a trailing THEN keyword (case-insensitive).
                    let header = strip_inline_comment(rest.trim());
                    let cond = strip_trailing_then(header.trim());
                    out.push(format!(
                        "{}if {} then",
                        indent(stack.len()),
                        translate_condition(cond)
                    ));
                    stack.push(Block::If);
                }
            }
            "ELSEIF" => {
                if stack.last() != Some(&Block::If) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ELSEIF without a matching IF".to_string(),
                    });
                }
                let header = strip_inline_comment(rest.trim());
                let cond = strip_trailing_then(header.trim());
                out.push(format!(
                    "{}elseif {} then",
                    indent(stack.len().saturating_sub(1)),
                    translate_condition(cond)
                ));
            }
            "ELSE" => {
                if stack.last() != Some(&Block::If) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ELSE without a matching IF".to_string(),
                    });
                }
                out.push(format!("{}else", indent(stack.len().saturating_sub(1))));
            }
            "ENDIF" => match stack.last() {
                Some(Block::EventIf) => {
                    stack.pop();
                }
                Some(Block::If) => {
                    stack.pop();
                    out.push(format!("{}end", indent(stack.len())));
                }
                _ => {
                    return Err(BasicError {
                        line: line_no,
                        message: "ENDIF without a matching IF".to_string(),
                    });
                }
            },
            "FOR" => {
                let header = strip_inline_comment(rest.trim());
                let header = translate_for(&header, line_no)?;
                out.push(format!("{}{}", indent(stack.len()), header));
                stack.push(Block::For);
            }
            "NEXT" => {
                if stack.pop() != Some(Block::For) {
                    return Err(BasicError {
                        line: line_no,
                        message: "NEXT without a matching FOR".to_string(),
                    });
                }
                out.push(format!("{}end", indent(stack.len())));
            }
            "WHILE" => {
                let condition = strip_inline_comment(rest.trim());
                out.push(format!(
                    "{}while {} do",
                    indent(stack.len()),
                    translate_condition(condition.trim())
                ));
                stack.push(Block::While);
            }
            "WEND" => {
                if stack.pop() != Some(Block::While) {
                    return Err(BasicError {
                        line: line_no,
                        message: "WEND without a matching WHILE".to_string(),
                    });
                }
                out.push(format!("{}end", indent(stack.len())));
            }
            "FUNCTION" => {
                if !stack.is_empty() {
                    return Err(BasicError {
                        line: line_no,
                        message: "FUNCTION must be at the top level (functions cannot nest or live inside a block)".to_string(),
                    });
                }
                let (name, params) = parse_function_header(rest.trim(), line_no)?;
                out.push(format!(
                    "{}function {}({})",
                    indent(stack.len()),
                    name,
                    params
                ));
                stack.push(Block::Function);
            }
            "ENDFUNCTION" => {
                if stack.pop() != Some(Block::Function) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ENDFUNCTION without a matching FUNCTION".to_string(),
                    });
                }
                out.push(format!("{}end", indent(stack.len())));
            }
            "RETURN" => {
                let expr = rest.trim();
                if stack.iter().any(|b| matches!(b, Block::Function)) {
                    if expr.is_empty() {
                        out.push(format!("{}return", indent(stack.len())));
                    } else {
                        out.push(format!("{}return {}", indent(stack.len()), expr));
                    }
                } else {
                    // Top level: `return` is only legal as the last
                    // statement of a chunk, so wrap it like END.
                    out.push(format!("{}do return end", indent(stack.len())));
                }
            }
            "CREATE" => {
                let expr = translate_create(&rest, line_no)?;
                // An IIFE statement must be prefixed with `;`: in Lua
                // a statement ending without one followed by a line
                // starting with `(` parses as a call on the previous
                // result ("attempt to call a string value"). The `;`
                // ends the previous statement. (As an assignment RHS
                // — `LET x = CREATE ...` — no prefix is needed.)
                let stmt = if expr.starts_with("(function()") {
                    format!(";{}", expr)
                } else {
                    expr
                };
                out.push(format!("{}{}", indent(stack.len()), stmt));
            }
            "MOVE" => {
                if in_event(&stack) {
                    let (target, coords) = translate_move_parts(&rest, line_no)?;
                    event_ctx(&mut stack)
                        .expect("in_event implies an Event on the stack")
                        .actions
                        .push(EventAction {
                            line: line_no,
                            action: "move_to".to_string(),
                            target: Some(strip_quotes(&target)),
                            arg: Some(coords),
                        });
                } else {
                    out.push(format!(
                        "{}{}",
                        indent(stack.len()),
                        translate_move(&rest, line_no)?
                    ));
                }
            }
            "DRAW" => {
                let (kind, arguments) = split_keyword(rest.trim());
                out.push(format!(
                    "{}{}",
                    indent(stack.len()),
                    translate_draw(&kind, &arguments, line_no)?
                ));
            }
            "SET" => {
                if in_event(&stack) {
                    let (first, _) = split_keyword(rest.trim());
                    match first.to_ascii_uppercase().as_str() {
                        "PHYSICS" | "LIGHT" | "MATERIAL" | "QUALITY" => {
                            return Err(BasicError {
                                line: line_no,
                                message: format!(
                                    "SET {} is not an event action (use plain SET obj, \"key\", value)",
                                    first.to_ascii_uppercase()
                                ),
                            });
                        }
                        _ => {}
                    }
                    let parts = split_outside_strings(&rest, ',');
                    let args: Vec<String> = parts.iter().map(|p| p.trim().to_string()).collect();
                    if args.len() != 3 {
                        return Err(BasicError {
                            line: line_no,
                            message: "inside an ON block, SET needs an object, a key and a value"
                                .to_string(),
                        });
                    }
                    let target = strip_quotes(&args[0]);
                    let key = strip_quotes(&args[1]);
                    event_ctx(&mut stack)
                        .expect("in_event implies an Event on the stack")
                        .actions
                        .push(EventAction {
                            line: line_no,
                            action: "set_property".to_string(),
                            target: Some(target),
                            arg: Some(format!("{}={}", key, args[2])),
                        });
                } else {
                    out.push(format!(
                        "{}{}",
                        indent(stack.len()),
                        translate_set(&rest, line_no)?
                    ));
                }
            }
            "DESTROY" => {
                if in_event(&stack) {
                    let target = rest.trim();
                    if target.is_empty() {
                        return Err(BasicError {
                            line: line_no,
                            message: "DESTROY needs an object".to_string(),
                        });
                    }
                    event_ctx(&mut stack)
                        .expect("in_event implies an Event on the stack")
                        .actions
                        .push(EventAction {
                            line: line_no,
                            action: "destroy_object".to_string(),
                            target: Some(strip_quotes(target)),
                            arg: None,
                        });
                } else {
                    out.push(format!(
                        "{}{}",
                        indent(stack.len()),
                        translate_destroy(&rest, line_no)?
                    ));
                }
            }
            "ADD" => {
                if !in_event(&stack) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ADD is only available inside an ON event block (ADD SCORE n)"
                            .to_string(),
                    });
                }
                let (first, tail) = split_keyword(rest.trim());
                if !first.eq_ignore_ascii_case("SCORE") {
                    return Err(BasicError {
                        line: line_no,
                        message: "inside an ON block, ADD only supports ADD SCORE n".to_string(),
                    });
                }
                let n = tail.trim();
                if n.is_empty() {
                    return Err(BasicError {
                        line: line_no,
                        message: "ADD SCORE needs a number".to_string(),
                    });
                }
                event_ctx(&mut stack)
                    .expect("in_event implies an Event on the stack")
                    .actions
                    .push(EventAction {
                        line: line_no,
                        action: "add_score".to_string(),
                        target: None,
                        arg: Some(n.to_string()),
                    });
            }
            "PLAY" => {
                if !in_event(&stack) {
                    return Err(BasicError {
                        line: line_no,
                        message: "PLAY SOUND is only available inside an ON event block in v0.1"
                            .to_string(),
                    });
                }
                let (first, tail) = split_keyword(rest.trim());
                if !first.eq_ignore_ascii_case("SOUND") {
                    return Err(BasicError {
                        line: line_no,
                        message: "inside an ON block, PLAY only supports PLAY SOUND \"name\""
                            .to_string(),
                    });
                }
                let file = strip_quotes(tail.trim());
                if file.is_empty() {
                    return Err(BasicError {
                        line: line_no,
                        message: "PLAY SOUND needs a non-empty sound name".to_string(),
                    });
                }
                event_ctx(&mut stack)
                    .expect("in_event implies an Event on the stack")
                    .actions
                    .push(EventAction {
                        line: line_no,
                        action: "play_sound".to_string(),
                        target: None,
                        arg: Some(file),
                    });
            }
            "ON" => {
                if in_event(&stack) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ON blocks cannot nest".to_string(),
                    });
                }
                let ctx = translate_on(rest.trim(), line_no)?;
                stack.push(Block::Event(ctx));
                out.push("--".to_string());
            }
            "EVERY" => {
                if in_event(&stack) {
                    return Err(BasicError {
                        line: line_no,
                        message: "ON blocks cannot nest".to_string(),
                    });
                }
                if !rest.trim().eq_ignore_ascii_case("FRAME") {
                    return Err(BasicError {
                        line: line_no,
                        message: "EVERY must be followed by FRAME (EVERY FRAME)".to_string(),
                    });
                }
                stack.push(Block::Event(EventCtx::new("every_frame", None)));
                out.push("--".to_string());
            }
            "ENDON" => {
                match stack.pop() {
                    Some(Block::Event(ctx)) => {
                        if ctx.actions.is_empty() {
                            return Err(BasicError {
                            line: line_no,
                            message: "ON block has no actions (add at least one of ADD SCORE, PLAY SOUND, MOVE, DESTROY, SET)".to_string(),
                        });
                        }
                        for (source_line, row) in emit_event_rows(&ctx) {
                            if let Some(output_line) = out.get_mut(source_line - 1) {
                                *output_line = format!("{}{}", indent(stack.len()), row);
                            }
                        }
                    }
                    Some(Block::EventIf) => {
                        return Err(BasicError {
                        line: line_no,
                        message: "ENDON while an IF inside the ON block is still open (missing ENDIF)".to_string(),
                    });
                    }
                    _ => {
                        return Err(BasicError {
                            line: line_no,
                            message: "ENDON without a matching ON".to_string(),
                        });
                    }
                }
            }
            "IMPORT" => {
                let (what, tail) = split_keyword(rest.trim());
                if !what.eq_ignore_ascii_case("GLB") {
                    return Err(BasicError {
                        line: line_no,
                        message: "only IMPORT GLB is supported in v0.1".to_string(),
                    });
                }
                let parts = split_outside_strings(&tail, ',');
                let args: Vec<String> = parts
                    .iter()
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect();
                if args.is_empty() || args.len() > 2 {
                    return Err(BasicError {
                        line: line_no,
                        message: "IMPORT GLB needs a path and an optional name".to_string(),
                    });
                }
                if args.len() == 1 {
                    out.push(format!("{}import_glb({})", indent(stack.len()), args[0]));
                } else {
                    out.push(format!(
                        "{}import_glb({}, {})",
                        indent(stack.len()),
                        args[0],
                        args[1]
                    ));
                }
            }
            "BIND" => {
                let (first, tail) = split_keyword(rest.trim());
                let (add, args_str) = if first.eq_ignore_ascii_case("ADD") {
                    (true, tail)
                } else {
                    (false, rest.trim().to_string())
                };
                let parts = split_outside_strings(&args_str, ',');
                let args: Vec<String> = parts
                    .iter()
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect();
                if args.len() != 2 {
                    return Err(BasicError {
                        line: line_no,
                        message: "BIND needs an action and an input (e.g. BIND \"jump\", \"Space\"; BIND ADD \"jump\", \"Pad A\")".to_string(),
                    });
                }
                let f = if add {
                    "bind_control_add"
                } else {
                    "bind_control"
                };
                out.push(format!(
                    "{}{}({}, {})",
                    indent(stack.len()),
                    f,
                    args[0],
                    args[1]
                ));
            }
            "UNBIND" => {
                let action = rest.trim();
                if action.is_empty() {
                    return Err(BasicError {
                        line: line_no,
                        message: "UNBIND needs an action (e.g. UNBIND \"jump\")".to_string(),
                    });
                }
                out.push(format!("{}unbind_control({})", indent(stack.len()), action));
            }
            "RESET" => {
                if !rest.trim().eq_ignore_ascii_case("CONTROLS") {
                    return Err(BasicError {
                        line: line_no,
                        message: "RESET needs CONTROLS (RESET CONTROLS)".to_string(),
                    });
                }
                out.push(format!("{}reset_controls()", indent(stack.len())));
            }
            "LIST" => {
                if !rest.trim().eq_ignore_ascii_case("CONTROLS") {
                    return Err(BasicError {
                        line: line_no,
                        message: "LIST needs CONTROLS (LIST CONTROLS)".to_string(),
                    });
                }
                out.push(format!("{}list_controls()", indent(stack.len())));
            }
            "STOP" | "END" => {
                // `do return end` ends the chunk but stays a legal
                // statement if more lines follow.
                out.push(format!("{}do return end", indent(stack.len())));
            }
            _ => {
                // Bare assignment (`x = 5`) or a raw Lua statement
                // (e.g. a direct `move_object(...)` call). A trailing
                // `; comment` is stripped outside strings.
                let code = strip_inline_comment(&line);
                let code = code.trim();
                if code.is_empty() {
                    continue;
                }
                out.push(format!(
                    "{}{}",
                    indent(stack.len()),
                    translate_assignment(code, line_no)?
                ));
            }
        }
    }

    if let Some(block) = stack.last() {
        let what = match block {
            Block::If => "IF",
            Block::For => "FOR",
            Block::While => "WHILE",
            Block::Function => "FUNCTION",
            Block::Event(_) | Block::EventIf => "ON",
        };
        return Err(BasicError {
            line: source.lines().count(),
            message: format!(
                "unclosed {} block (missing ENDIF / NEXT / WEND / ENDFUNCTION / ENDON)",
                what
            ),
        });
    }

    Ok(out.join("\n"))
}

fn indent(depth: usize) -> String {
    "    ".repeat(depth)
}

/// Translate a bounded screen-space drawing statement to the same Lua globals
/// available to Lua scripts: `DRAW RECT ...`, `DRAW CIRCLE ...`,
/// `DRAW LINE ...`, or `DRAW BEZIER ...` (a cubic Bézier stroke).
fn translate_draw(kind: &str, arguments: &str, line_no: usize) -> Result<String, BasicError> {
    let (function, expected, usage) = match kind.to_ascii_uppercase().as_str() {
        "RECT" => ("draw_rect", 8, "DRAW RECT x, y, width, height, r, g, b, a"),
        "CIRCLE" => ("draw_circle", 7, "DRAW CIRCLE x, y, radius, r, g, b, a"),
        "LINE" => (
            "draw_line",
            9,
            "DRAW LINE x1, y1, x2, y2, width, r, g, b, a",
        ),
        "BEZIER" => (
            "draw_cubic_bezier",
            13,
            "DRAW BEZIER x0, y0, c1x, c1y, c2x, c2y, x3, y3, width, r, g, b, a",
        ),
        _ => {
            return Err(BasicError {
                line: line_no,
                message: "DRAW supports RECT, CIRCLE, LINE, or BEZIER".to_string(),
            });
        }
    };
    let cleaned = strip_inline_comment(arguments);
    let parts = split_outside_strings(&cleaned, ',');
    let args: Vec<String> = parts
        .iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if args.len() != expected {
        return Err(BasicError {
            line: line_no,
            message: format!("{usage} (got {} arguments)", args.len()),
        });
    }
    Ok(format!("{function}({})", args.join(", ")))
}

/// True while the top of the block stack is inside an `ON` block
/// (directly, or inside its `IF`).
fn in_event(stack: &[Block]) -> bool {
    matches!(stack.last(), Some(Block::Event(_)) | Some(Block::EventIf))
}

/// The `EventCtx` of the innermost open `ON` block, if any.
fn event_ctx(stack: &mut [Block]) -> Option<&mut EventCtx> {
    stack.iter_mut().rev().find_map(|b| match b {
        Block::Event(ctx) => Some(ctx),
        _ => None,
    })
}

/// Split a line into (first word, rest) at the first whitespace,
/// respecting nothing else. `line` must already be trimmed.
fn split_keyword(line: &str) -> (String, String) {
    match line.find(|c: char| c.is_whitespace()) {
        Some(i) => (line[..i].to_string(), line[i..].trim_start().to_string()),
        None => (line.to_string(), String::new()),
    }
}

/// Advance quote state while respecting backslash escapes inside strings.
fn update_string_state(in_string: &mut bool, escaped: &mut bool, c: char) {
    if *in_string {
        if *escaped {
            *escaped = false;
        } else if c == '\\' {
            *escaped = true;
        } else if c == '"' {
            *in_string = false;
        }
    } else if c == '"' {
        *in_string = true;
        *escaped = false;
    }
}

/// Translate whole-word `TRUE`/`FALSE` to Lua `true`/`false`
/// outside double-quoted strings.
fn translate_booleans(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            out.push(c);
            i += 1;
            let mut in_string = true;
            let mut escaped = false;
            while i < chars.len() && in_string {
                let next = chars[i];
                out.push(next);
                update_string_state(&mut in_string, &mut escaped, next);
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            match word.to_ascii_uppercase().as_str() {
                "TRUE" => out.push_str("true"),
                "FALSE" => out.push_str("false"),
                _ => out.push_str(&word),
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Strip one pair of surrounding double quotes, if present.
fn strip_quotes(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// A Lua string literal for `s` (with `\` and `"` escaped).
fn lua_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn lua_opt_string(o: &Option<String>) -> String {
    match o {
        Some(s) => lua_string(s),
        None => "nil".to_string(),
    }
}

/// `PRINT` arguments: `;` outside strings separates items.
fn print_args(rest: &str) -> String {
    let parts = split_outside_strings(rest, ';');
    let items: Vec<String> = parts
        .iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect();
    items.join(", ")
}

/// Translate `x = <expr>` (with optional `CREATE ...` on the RHS).
/// A line that is not an assignment passes through unchanged.
fn translate_assignment(code: &str, line_no: usize) -> Result<String, BasicError> {
    // Find a top-level `=` outside strings, not part of ==, >=, <=, ~=.
    let bytes: Vec<char> = code.chars().collect();
    let mut in_str = false;
    let mut escaped = false;
    let mut eq_at: Option<usize> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if !in_str && c == '=' {
            let prev = if i > 0 { bytes[i - 1] } else { ' ' };
            let next = bytes.get(i + 1).copied().unwrap_or(' ');
            if prev != '=' && prev != '<' && prev != '>' && prev != '~' && next != '=' {
                eq_at = Some(i);
                break;
            }
        }
        update_string_state(&mut in_str, &mut escaped, c);
        i += 1;
    }
    let Some(eq) = eq_at else {
        return Ok(code.to_string());
    };
    let lhs: String = bytes[..eq].iter().collect();
    let rhs: String = bytes[eq + 1..].iter().collect();
    let lhs = lhs.trim();
    let rhs = rhs.trim();
    if lhs.is_empty() || rhs.is_empty() {
        return Err(BasicError {
            line: line_no,
            message: format!("malformed assignment: `{}`", code),
        });
    }
    // `LET x = CREATE SPRITE "name"` -> `x = create_object(...)`.
    let rhs = translate_create_expr(rhs, line_no)?;
    Ok(format!("{} = {}", lhs, rhs))
}

/// If `expr` starts with CREATE, translate it to a create_object call
/// expression; otherwise return it unchanged.
fn translate_create_expr(expr: &str, line_no: usize) -> Result<String, BasicError> {
    let (kw, rest) = split_keyword(expr.trim());
    if kw.eq_ignore_ascii_case("CREATE") {
        translate_create(&rest, line_no)
    } else {
        Ok(expr.to_string())
    }
}

/// `CREATE SPRITE "name"[, "asset", x, y[, z]]` /
/// `CREATE MODEL "name"[, "asset", x, y, z]` /
/// `CREATE BOX "name"[, x, y, z]` / `CREATE LIGHT "name"[, TYPE, intensity]`
/// -> a `create_object(...)` expression. With an asset or light
/// extras, wraps the call so the extras are set and the id returned.
fn translate_create(rest: &str, line_no: usize) -> Result<String, BasicError> {
    let (kind, args) = split_keyword(rest.trim());
    let kind_up = kind.to_ascii_uppercase();
    let kind_lua = match kind_up.as_str() {
        "SPRITE" => "sprite",
        "MODEL" => "model",
        "BOX" => "box",
        "LIGHT" => "light",
        "CAMERA" => "camera",
        "TEXT" => "text",
        _ => {
            return Err(BasicError {
                line: line_no,
                message: format!(
                    "unknown CREATE kind `{}` (expected SPRITE, MODEL, BOX, LIGHT, CAMERA or TEXT)",
                    kind
                ),
            });
        }
    };
    let parts = split_outside_strings(&args, ',');
    let trimmed: Vec<String> = parts.iter().map(|s| s.trim().to_string()).collect();
    let name = trimmed.first().cloned().unwrap_or_default();
    if name.is_empty() {
        return Err(BasicError {
            line: line_no,
            message: format!("CREATE {} needs a name", kind),
        });
    }
    match kind_up.as_str() {
        "LIGHT" => {
            if trimmed.len() > 3 {
                return Err(BasicError {
                    line: line_no,
                    message: "CREATE LIGHT takes at most a type and an intensity (e.g. CREATE LIGHT \"Sun\", DIRECTIONAL, 1.5)".to_string(),
                });
            }
            let mut stmts = vec![format!(
                "local _id = create_object({}, \"light\", 0, 0, 0)",
                name
            )];
            if let Some(ty) = trimmed.get(1).filter(|s| !s.is_empty()) {
                let ty = strip_quotes(ty);
                match crate::engine::parse_light_type(&ty) {
                    Some(_) => stmts.push(format!(
                        "set_property(_id, \"light_type\", \"{}\")",
                        ty.to_ascii_lowercase()
                    )),
                    None => {
                        return Err(BasicError {
                            line: line_no,
                            message: format!(
                                "unknown light type `{}` (expected DIRECTIONAL, POINT, SPOT, AMBIENT or HEMISPHERE)",
                                ty
                            ),
                        });
                    }
                }
            }
            if let Some(intensity) = trimmed.get(2).filter(|s| !s.is_empty()) {
                stmts.push(format!("set_property(_id, \"intensity\", {})", intensity));
            }
            if stmts.len() == 1 {
                Ok(format!("create_object({}, \"light\", 0, 0, 0)", name))
            } else {
                Ok(format!(
                    "(function() {}; return _id end)()",
                    stmts.join("; ")
                ))
            }
        }
        "SPRITE" | "MODEL" => {
            // After the name: an optional quoted asset, then x, y, z.
            let mut asset: Option<String> = None;
            let mut nums: Vec<String> = Vec::new();
            for p in &trimmed[1..] {
                if p.starts_with('"') && asset.is_none() && nums.is_empty() {
                    asset = Some(p.clone());
                } else {
                    nums.push(p.clone());
                }
            }
            if nums.len() > 3 {
                return Err(BasicError {
                    line: line_no,
                    message: format!("CREATE {} takes at most x, y, z after the asset", kind_up),
                });
            }
            let x = nums.first().cloned().unwrap_or_else(|| "0".to_string());
            let y = nums.get(1).cloned().unwrap_or_else(|| "0".to_string());
            let z = nums.get(2).cloned().unwrap_or_else(|| "0".to_string());
            let create = format!(
                "create_object({}, \"{}\", {}, {}, {})",
                name, kind_lua, x, y, z
            );
            match asset {
                Some(a) => Ok(format!(
                    "(function() local _id = {}; set_property(_id, \"asset\", {}); return _id end)()",
                    create, a
                )),
                None => Ok(create),
            }
        }
        _ => {
            // BOX / CAMERA / TEXT: numeric x, y, z only.
            let nums = &trimmed[1..];
            if nums.len() > 3 {
                return Err(BasicError {
                    line: line_no,
                    message: format!("CREATE {} takes at most x, y, z", kind_up),
                });
            }
            let x = nums.first().cloned().unwrap_or_else(|| "0".to_string());
            let y = nums.get(1).cloned().unwrap_or_else(|| "0".to_string());
            let z = nums.get(2).cloned().unwrap_or_else(|| "0".to_string());
            Ok(format!(
                "create_object({}, \"{}\", {}, {}, {})",
                name, kind_lua, x, y, z
            ))
        }
    }
}

/// Split a `MOVE obj, x, y[, z]` argument list into
/// (object, `"x, y"` or `"x, y, z"`).
fn translate_move_parts(rest: &str, line_no: usize) -> Result<(String, String), BasicError> {
    let parts = split_outside_strings(rest, ',');
    let args: Vec<String> = parts.iter().map(|p| p.trim().to_string()).collect();
    if args.len() < 3 || args.len() > 4 {
        return Err(BasicError {
            line: line_no,
            message: "MOVE needs an object and x, y (e.g. MOVE hero, 10, 20)".to_string(),
        });
    }
    let coords = args[1..].join(", ");
    Ok((args[0].clone(), coords))
}

/// `MOVE obj, x, y[, z]` -> `move_object(obj, x, y, z)` (z defaults to 0).
fn translate_move(rest: &str, line_no: usize) -> Result<String, BasicError> {
    let (obj, coords) = translate_move_parts(rest, line_no)?;
    let mut parts: Vec<&str> = coords.split(", ").collect();
    while parts.len() < 3 {
        parts.push("0");
    }
    Ok(format!(
        "move_object({}, {}, {}, {})",
        obj, parts[0], parts[1], parts[2]
    ))
}

/// `SET obj, "key", value` -> `set_property(obj, "key", value)`.
/// Also the `SET PHYSICS|LIGHT|MATERIAL ...` and `SET QUALITY ...`
/// sub-forms (see the reference).
fn translate_set(rest: &str, line_no: usize) -> Result<String, BasicError> {
    let (first, tail) = split_keyword(rest.trim());
    match first.to_ascii_uppercase().as_str() {
        "PHYSICS" | "LIGHT" | "MATERIAL" => translate_set_category(&first, &tail, line_no),
        "QUALITY" => {
            let mode = tail.trim();
            if mode.is_empty() {
                return Err(BasicError {
                    line: line_no,
                    message: "SET QUALITY needs a mode (AUTO, RASTER, RAYTRACED or PATHTRACING)"
                        .to_string(),
                });
            }
            if mode.contains(char::is_whitespace) {
                return Err(BasicError {
                    line: line_no,
                    message: format!("SET QUALITY takes one mode, got `{}`", mode),
                });
            }
            match crate::engine::parse_quality_mode(mode) {
                Some(m) => Ok(format!(
                    "set_quality(\"{}\")",
                    crate::engine::quality_mode_name(m)
                )),
                None => Err(BasicError {
                    line: line_no,
                    message: format!(
                        "unknown quality mode `{}` (expected AUTO, RASTER, RAYTRACED or PATHTRACING)",
                        mode
                    ),
                }),
            }
        }
        _ => {
            let parts = split_outside_strings(rest, ',');
            let args: Vec<String> = parts.iter().map(|p| p.trim().to_string()).collect();
            if args.len() < 3 {
                return Err(BasicError {
                    line: line_no,
                    message: "SET needs an object, a key and a value".to_string(),
                });
            }
            if args.len() > 3 {
                return Err(BasicError {
                    line: line_no,
                    message: "SET accepts exactly an object, a key and a value".to_string(),
                });
            }
            Ok(format!(
                "set_property({}, {}, {})",
                args[0], args[1], args[2]
            ))
        }
    }
}

/// `SET PHYSICS|LIGHT|MATERIAL obj, "key", value` (quoted form) or
/// `SET PHYSICS obj, KEY value` (bare form) -> `set_property(...)`.
/// Key aliases are canonicalised (`bounce` -> `restitution`,
/// `gravity` -> `gravity_scale`, `static` -> `is_static`,
/// `colour` stays `colour`, ...). A colour key with three separate
/// numbers (`SET LIGHT "Lamp", "colour", 1.0, 0.9, 0.7`) is joined
/// into one `"1.0, 0.9, 0.7"` string.
fn translate_set_category(
    category: &str,
    tail: &str,
    line_no: usize,
) -> Result<String, BasicError> {
    let err = || BasicError {
        line: line_no,
        message: format!(
            "SET {} needs an object, a key and a value (e.g. SET {} \"Player\", \"mass\", 2.0)",
            category.to_ascii_uppercase(),
            category.to_ascii_uppercase()
        ),
    };
    let parts = split_outside_strings(tail, ',');
    let args: Vec<String> = parts.iter().map(|p| p.trim().to_string()).collect();
    let (obj, key, value) = match args.len() {
        0 | 1 => return Err(err()),
        2 => {
            // Bare form: `SET PHYSICS hero, MASS 2.5`.
            let (k, v) = split_keyword(&args[1]);
            if k.is_empty() || v.is_empty() {
                return Err(err());
            }
            (args[0].clone(), k, v)
        }
        _ => {
            // Quoted form: `SET PHYSICS "Player", "mass", 2.0`
            // (or a colour with three separate numbers).
            let key = strip_quotes(&args[1]);
            let value = if args.len() > 3 {
                let key_l = key.to_ascii_lowercase();
                if matches!(
                    key_l.as_str(),
                    "colour"
                        | "color"
                        | "base_colour"
                        | "base_color"
                        | "light_colour"
                        | "light_color"
                ) {
                    format!("\"{}\"", args[2..].join(", "))
                } else {
                    return Err(BasicError {
                        line: line_no,
                        message: format!(
                            "SET {} \"{}\" takes one value, got {}",
                            category.to_ascii_uppercase(),
                            key,
                            args.len() - 2
                        ),
                    });
                }
            } else {
                args[2].clone()
            };
            (args[0].clone(), key, value)
        }
    };
    let key = canonical_property_key(&key);
    Ok(format!("set_property({}, \"{}\", {})", obj, key, value))
}

/// Canonical property key for a `SET PHYSICS|LIGHT|MATERIAL` key
/// (aliases -> the key the engine stores).
fn canonical_property_key(key: &str) -> String {
    match key.to_ascii_lowercase().as_str() {
        "bounce" => "restitution".to_string(),
        "gravity" => "gravity_scale".to_string(),
        "static" => "is_static".to_string(),
        "enabled" => "physics_enabled".to_string(),
        "color" => "colour".to_string(),
        "base_color" => "base_colour".to_string(),
        "light_color" => "light_colour".to_string(),
        "emissive" => "emissive_strength".to_string(),
        "angle" => "angle_deg".to_string(),
        other => other.to_string(),
    }
}

/// `DESTROY obj` -> `destroy_object(obj)`.
fn translate_destroy(rest: &str, line_no: usize) -> Result<String, BasicError> {
    let target = rest.trim();
    if target.is_empty() {
        return Err(BasicError {
            line: line_no,
            message: "DESTROY needs an object (e.g. DESTROY \"Coin\")".to_string(),
        });
    }
    if target.contains(',') {
        return Err(BasicError {
            line: line_no,
            message: "DESTROY takes one object".to_string(),
        });
    }
    Ok(format!("destroy_object({})", target))
}

/// `ON START` / `ON COLLISION "a", "b"` / `ON KEY "Space"` /
/// `ON CLICK "obj"` -> an [`EventCtx`].
fn translate_on(rest: &str, line_no: usize) -> Result<EventCtx, BasicError> {
    let err = || {
        BasicError {
        line: line_no,
        message: "ON needs a trigger: ON START, ON COLLISION \"a\", \"b\", ON KEY \"Space\", ON CLICK \"obj\", or EVERY FRAME".to_string(),
    }
    };
    let (trigger, tail) = split_keyword(rest.trim());
    match trigger.to_ascii_uppercase().as_str() {
        "START" => {
            if !tail.trim().is_empty() {
                return Err(err());
            }
            Ok(EventCtx::new("on_start", None))
        }
        "COLLISION" => {
            let parts = split_outside_strings(&tail, ',');
            let args: Vec<String> = parts
                .iter()
                .map(|p| strip_quotes(p.trim()))
                .filter(|p| !p.is_empty())
                .collect();
            if args.len() != 2 {
                return Err(err());
            }
            Ok(EventCtx::new(
                "on_collision",
                Some(format!("{},{}", args[0], args[1])),
            ))
        }
        "KEY" => {
            let key = strip_quotes(tail.trim());
            if key.is_empty() || key.contains(char::is_whitespace) {
                return Err(err());
            }
            Ok(EventCtx::new("on_key_press", Some(key)))
        }
        "CLICK" => {
            let obj = strip_quotes(tail.trim());
            if obj.is_empty() {
                return Err(err());
            }
            Ok(EventCtx::new("on_click", Some(obj)))
        }
        _ => Err(err()),
    }
}

/// An `IF` inside an `ON` block: `IF VISIBLE "obj" THEN` /
/// `IF SCORE > n THEN` / `IF ALWAYS THEN` -> (condition, arg).
fn translate_event_condition(
    cond: &str,
    line_no: usize,
) -> Result<(String, Option<String>), BasicError> {
    let err = || BasicError {
        line: line_no,
        message: "inside an ON block, IF needs VISIBLE \"obj\", SCORE > n or ALWAYS".to_string(),
    };
    let upper = cond.to_ascii_uppercase();
    if upper == "ALWAYS" {
        return Ok(("always".to_string(), None));
    }
    if upper.starts_with("VISIBLE")
        && (upper.len() == 7
            || upper
                .as_bytes()
                .get(7)
                .map(|b| b.is_ascii_whitespace())
                .unwrap_or(false))
    {
        let name = strip_quotes(cond[7..].trim());
        if name.is_empty() {
            return Err(err());
        }
        return Ok(("is_visible".to_string(), Some(name)));
    }
    if upper.starts_with("SCORE") {
        let rest = cond[5..].trim();
        let Some(threshold) = rest.strip_prefix('>') else {
            return Err(err());
        };
        let threshold = threshold.trim();
        let Ok(value) = threshold.parse::<f32>() else {
            return Err(err());
        };
        if !value.is_finite() {
            return Err(err());
        }
        return Ok((
            "score_greater_than".to_string(),
            Some(threshold.to_string()),
        ));
    }
    Err(err())
}

/// One `add_event_row(...)` call per collected action.
fn emit_event_rows(ctx: &EventCtx) -> Vec<(usize, String)> {
    ctx.actions
        .iter()
        .map(|a| {
            (
                a.line,
                format!(
                    "add_event_row({}, {}, {}, {}, {}, {}, {})",
                    lua_string(&ctx.when),
                    lua_string(&ctx.condition),
                    lua_string(&a.action),
                    lua_opt_string(&ctx.when_arg),
                    lua_opt_string(&ctx.condition_arg),
                    lua_opt_string(&a.target),
                    lua_opt_string(&a.arg),
                ),
            )
        })
        .collect()
}

/// `FUNCTION name(a, b)` -> (name, `"a, b"`).
fn parse_function_header(rest: &str, line_no: usize) -> Result<(String, String), BasicError> {
    let err = || BasicError {
        line: line_no,
        message: "FUNCTION needs a name and parameters (e.g. FUNCTION add(a, b))".to_string(),
    };
    let open = rest.find('(').ok_or_else(err)?;
    let close = rest.rfind(')').ok_or_else(err)?;
    if close < open {
        return Err(err());
    }
    let name = rest[..open].trim().to_string();
    if !is_identifier(&name) {
        return Err(err());
    }
    let params = rest[open + 1..close].trim().to_string();
    if !params.is_empty() {
        for p in params.split(',') {
            if !is_identifier(p.trim()) {
                return Err(err());
            }
        }
    }
    if !rest[close + 1..].trim().is_empty() {
        return Err(err());
    }
    Ok((name, params))
}

/// `FOR i = 1 TO 10 [STEP 2]` -> `for i = 1, 10[, 2] do`.
fn translate_for(rest: &str, line_no: usize) -> Result<String, BasicError> {
    let err = || BasicError {
        line: line_no,
        message: "FOR needs `FOR var = start TO end [STEP step]`".to_string(),
    };
    let (var, after_eq) = match rest.split_once('=') {
        Some((v, a)) => (v.trim().to_string(), a.trim().to_string()),
        None => return Err(err()),
    };
    if var.is_empty() || !is_identifier(&var) {
        return Err(err());
    }
    // Split `start TO end [STEP step]` on the TO / STEP keywords.
    let (start, tail) = split_word_ci(&after_eq, "TO").ok_or_else(err)?;
    let (end, step) = match split_word_ci(tail.trim(), "STEP") {
        Some((e, s)) => (e.trim().to_string(), Some(s.trim().to_string())),
        None => (tail.trim().to_string(), None),
    };
    if start.trim().is_empty() || end.is_empty() {
        return Err(err());
    }
    match step {
        Some(s) if !s.is_empty() => {
            Ok(format!("for {} = {}, {}, {} do", var, start.trim(), end, s))
        }
        _ => Ok(format!("for {} = {}, {} do", var, start.trim(), end)),
    }
}

/// Translate a Basic condition to Lua: `=` -> `==`, `<>` -> `~=`,
/// `AND`/`OR`/`NOT` -> `and`/`or`/`not` (outside strings only).
fn translate_condition(cond: &str) -> String {
    let chars: Vec<char> = cond.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '"' {
            // Copy the whole string literal verbatim.
            out.push(c);
            i += 1;
            let mut in_string = true;
            let mut escaped = false;
            while i < chars.len() && in_string {
                let next = chars[i];
                out.push(next);
                update_string_state(&mut in_string, &mut escaped, next);
                i += 1;
            }
            continue;
        }
        if c == '<' && chars.get(i + 1) == Some(&'>') {
            out.push_str("~=");
            i += 2;
            continue;
        }
        if c == '=' {
            let prev = if i > 0 { chars[i - 1] } else { ' ' };
            let next = chars.get(i + 1).copied().unwrap_or(' ');
            if prev != '=' && prev != '<' && prev != '>' && prev != '~' && next != '=' {
                out.push_str("==");
                i += 1;
                continue;
            }
        }
        if c.is_ascii_alphabetic() {
            // Read a word and map AND/OR/NOT.
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            match word.to_ascii_uppercase().as_str() {
                "AND" => out.push_str("and"),
                "OR" => out.push_str("or"),
                "NOT" => out.push_str("not"),
                _ => out.push_str(&word),
            }
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Strip a trailing `THEN` keyword (case-insensitive) from an IF line.
fn strip_trailing_then(s: &str) -> &str {
    let trimmed = s.trim_end();
    let upper = trimmed.to_ascii_uppercase();
    if let Some(rest) = upper.strip_suffix("THEN") {
        // Only strip when THEN is a whole word.
        let before = &trimmed[..rest.len()];
        if before.is_empty() || before.ends_with(|c: char| c.is_whitespace()) {
            return before.trim_end();
        }
    }
    s
}

/// Split `s` on `delim` outside double-quoted strings.
fn split_outside_strings(s: &str, delim: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut escaped = false;
    for c in s.chars() {
        if c == delim && !in_str {
            parts.push(cur);
            cur = String::new();
        } else {
            cur.push(c);
        }
        update_string_state(&mut in_str, &mut escaped, c);
    }
    parts.push(cur);
    parts
}

/// Strip a `;` comment (outside strings) from a non-PRINT line.
fn strip_inline_comment(line: &str) -> String {
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if c == ';' && !in_str {
            return line[..i].to_string();
        }
        update_string_state(&mut in_str, &mut escaped, c);
    }
    line.to_string()
}

/// Split `s` on the first whole-word occurrence of `word`
/// (case-insensitive, outside strings). Returns (before, after).
fn split_word_ci(s: &str, word: &str) -> Option<(String, String)> {
    let chars: Vec<char> = s.chars().collect();
    let w: Vec<char> = word.chars().collect();
    let mut in_str = false;
    let mut escaped = false;
    let mut i = 0;
    while i + w.len() <= chars.len() {
        let c = chars[i];
        if c == '"' {
            update_string_state(&mut in_str, &mut escaped, c);
            i += 1;
            continue;
        }
        if !in_str {
            let before_ok =
                i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_');
            let after_ok = i + w.len() == chars.len()
                || !(chars[i + w.len()].is_ascii_alphanumeric() || chars[i + w.len()] == '_');
            if before_ok
                && after_ok
                && chars[i..i + w.len()]
                    .iter()
                    .zip(w.iter())
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                let before: String = chars[..i].iter().collect();
                let after: String = chars[i + w.len()..].iter().collect();
                return Some((before, after));
            }
        }
        update_string_state(&mut in_str, &mut escaped, c);
        i += 1;
    }
    None
}

fn is_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .enumerate()
            .all(|(i, c)| c.is_ascii_alphabetic() || c == '_' || (i > 0 && c.is_ascii_digit()))
        && !matches!(
            s,
            "and"
                | "break"
                | "do"
                | "else"
                | "elseif"
                | "end"
                | "false"
                | "for"
                | "function"
                | "goto"
                | "if"
                | "in"
                | "local"
                | "nil"
                | "not"
                | "or"
                | "repeat"
                | "return"
                | "then"
                | "true"
                | "until"
                | "while"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transpile_preserves_line_numbers() {
        // The debugger's Basic breakpoints depend on this: one
        // Lua line out per Basic line in, for every construct the
        // transpiler supports, so Basic line N IS Lua line N.
        let src = "REM a comment\n\
             \n\
             LET x = 40\n\
             LET y = 2\n\
             IF x > 10 THEN\n\
             PRINT x + y\n\
             ELSE\n\
             PRINT 0\n\
             ENDIF\n\
             FOR i = 1 TO 3\n\
             PRINT i\n\
             NEXT\n\
             WHILE x > 0\n\
             LET x = x - 1\n\
             WEND\n\
             FUNCTION double(n)\n\
             RETURN n * 2\n\
             ENDFUNCTION\n\
             PRINT double(21)\n\
             ; trailing comment\n";
        let lua = transpile(src).expect("transpiles");
        assert_eq!(
            lua.lines().count(),
            src.lines().count(),
            "Lua output must have exactly one line per Basic line:\n{lua}"
        );
        // Spot-check the mapping: Basic line 6 (PRINT x + y) is
        // Lua line 6, and the FUNCTION body maps line for line.
        let lines: Vec<&str> = lua.lines().collect();
        assert!(lines[5].contains("print"), "line 6: {}", lines[5]);
        assert!(lines[5].contains("x + y"), "line 6: {}", lines[5]);
        assert!(lines[15].contains("function"), "line 16: {}", lines[15]);
        assert!(lines[16].contains("return"), "line 17: {}", lines[16]);
    }

    #[test]
    fn rem_and_semicolon_comments() {
        assert_eq!(transpile("REM hello world").unwrap(), "--hello world");
        assert_eq!(transpile("; hello").unwrap(), "-- hello");
        assert_eq!(
            transpile("x = 5 ; set x").unwrap(),
            "x = 5",
            "inline ; comment is stripped"
        );
    }

    #[test]
    fn print_string_and_items() {
        assert_eq!(transpile("PRINT \"hello\"").unwrap(), "print(\"hello\")");
        assert_eq!(
            transpile("PRINT \"Score: \"; score").unwrap(),
            "print(\"Score: \", score)"
        );
        assert_eq!(transpile("PRINT").unwrap(), "print()");
        assert_eq!(
            transpile("print \"lowercase works\"").unwrap(),
            "print(\"lowercase works\")"
        );
    }

    #[test]
    fn let_and_bare_assignment() {
        assert_eq!(transpile("LET x = 5").unwrap(), "x = 5");
        assert_eq!(transpile("x = 5").unwrap(), "x = 5");
        assert_eq!(transpile("x = x + 1").unwrap(), "x = x + 1");
    }

    #[test]
    fn booleans_translate_everywhere() {
        assert_eq!(transpile("x = TRUE").unwrap(), "x = true");
        assert_eq!(
            transpile("SET hero, \"visible\", FALSE").unwrap(),
            "set_property(hero, \"visible\", false)"
        );
        // Inside a string literal TRUE/FALSE are untouched.
        assert_eq!(
            transpile("PRINT \"TRUE or FALSE?\"").unwrap(),
            "print(\"TRUE or FALSE?\")"
        );
        let lua = transpile("IF flag = TRUE THEN\nENDIF").unwrap();
        assert!(lua.contains("if flag == true then"), "got: {lua}");
    }

    #[test]
    fn if_then_else_endif() {
        let lua =
            transpile("IF x = 5 THEN\n  PRINT \"five\"\nELSE\n  PRINT \"other\"\nENDIF").unwrap();
        assert_eq!(
            lua,
            "if x == 5 then\n    print(\"five\")\nelse\n    print(\"other\")\nend"
        );
    }

    #[test]
    fn condition_operators_translate() {
        let lua = transpile("IF a <> b AND c >= 2 OR NOT d THEN\nENDIF").unwrap();
        assert!(
            lua.contains("if a ~= b and c >= 2 or not d then"),
            "got: {lua}"
        );
        // `=` inside a string literal is untouched.
        let lua = transpile("IF name = \"a=b\" THEN\nENDIF").unwrap();
        assert!(lua.contains("if name == \"a=b\" then"), "got: {lua}");
    }

    #[test]
    fn elseif_translates() {
        let lua =
            transpile("IF x = 1 THEN\n  PRINT \"one\"\nELSEIF x = 2 THEN\n  PRINT \"two\"\nENDIF")
                .unwrap();
        assert!(lua.contains("elseif x == 2 then"), "got: {lua}");
    }

    #[test]
    fn condition_headers_strip_inline_comments_outside_strings() {
        let lua = transpile(
            "IF TRUE THEN ; if comment\nELSEIF name = \"a;b\" THEN ; elseif comment\nENDIF\nWHILE FALSE ; while comment\nWEND",
        )
        .unwrap();
        assert_eq!(
            lua,
            "if true then\nelseif name == \"a;b\" then\nend\nwhile false do\nend"
        );
    }

    #[test]
    fn for_next_and_step() {
        let lua = transpile("FOR i = 1 TO 10\n  PRINT i\nNEXT").unwrap();
        assert_eq!(lua, "for i = 1, 10 do\n    print(i)\nend");
        let lua = transpile("FOR i = 10 TO 1 STEP -1\nNEXT").unwrap();
        assert_eq!(lua, "for i = 10, 1, -1 do\nend");
    }

    #[test]
    fn for_headers_strip_inline_comments() {
        let lua = transpile("FOR i = 1 TO 2 ; loop\nNEXT").unwrap();
        assert_eq!(lua, "for i = 1, 2 do\nend");
        let lua = transpile("FOR i = 2 TO 1 STEP -1 ; reverse\nNEXT").unwrap();
        assert_eq!(lua, "for i = 2, 1, -1 do\nend");
    }

    #[test]
    fn escaped_quotes_are_respected_by_string_scanners() {
        let lua = transpile(
            r#"IF label = "THEN \"AND\"" THEN
PRINT "say \"TRUE\"; FALSE"
ENDIF"#,
        )
        .unwrap();
        assert_eq!(
            lua,
            r#"if label == "THEN \"AND\"" then
    print("say \"TRUE\"; FALSE")
end"#
        );

        let non_assignment = r#"call "equals \"= inside""#;
        assert_eq!(
            strip_inline_comment(r#"x = "say \"TRUE\"; FALSE"; trailing comment"#),
            r#"x = "say \"TRUE\"; FALSE""#
        );
        assert_eq!(
            translate_assignment(non_assignment, 1).unwrap(),
            non_assignment
        );
    }

    #[test]
    fn while_wend() {
        let lua = transpile("WHILE n < 3\n  n = n + 1\nWEND").unwrap();
        assert_eq!(lua, "while n < 3 do\n    n = n + 1\nend");
    }

    #[test]
    fn create_sprite_and_model() {
        assert_eq!(
            transpile("CREATE SPRITE \"hero\"").unwrap(),
            "create_object(\"hero\", \"sprite\", 0, 0, 0)"
        );
        let lua = transpile("LET tree = CREATE MODEL \"tree\", \"models/oak.glb\"").unwrap();
        assert!(
            lua.contains("tree = (function() local _id = create_object(\"tree\", \"model\", 0, 0, 0); set_property(_id, \"asset\", \"models/oak.glb\"); return _id end)()"),
            "got: {lua}"
        );
        assert_eq!(
            transpile("CREATE BOX \"crate\"").unwrap(),
            "create_object(\"crate\", \"box\", 0, 0, 0)"
        );
    }

    #[test]
    fn create_with_asset_and_position() {
        // IIFE statements carry a leading `;` (see the CREATE arm:
        // without it, Lua parses a following `(` line as a call on
        // the previous result).
        assert_eq!(
            transpile("CREATE SPRITE \"Player\", \"sprites/player.png\", 0, 0").unwrap(),
            ";(function() local _id = create_object(\"Player\", \"sprite\", 0, 0, 0); set_property(_id, \"asset\", \"sprites/player.png\"); return _id end)()"
        );
        assert_eq!(
            transpile("CREATE MODEL \"Oak Tree\", \"models/oak.glb\", -3, 0, -2").unwrap(),
            ";(function() local _id = create_object(\"Oak Tree\", \"model\", -3, 0, -2); set_property(_id, \"asset\", \"models/oak.glb\"); return _id end)()"
        );
        assert_eq!(
            transpile("CREATE BOX \"Crate\", 2, 1, 0").unwrap(),
            "create_object(\"Crate\", \"box\", 2, 1, 0)"
        );
        // Position without an asset.
        assert_eq!(
            transpile("CREATE SPRITE \"Coin\", 2, 1").unwrap(),
            "create_object(\"Coin\", \"sprite\", 2, 1, 0)"
        );
    }

    #[test]
    fn create_light_with_type_and_intensity() {
        let lua = transpile("CREATE LIGHT \"Sun\", DIRECTIONAL, 1.5").unwrap();
        assert!(
            lua.contains("create_object(\"Sun\", \"light\", 0, 0, 0)"),
            "got: {lua}"
        );
        assert!(
            lua.contains("set_property(_id, \"light_type\", \"directional\")"),
            "got: {lua}"
        );
        assert!(
            lua.contains("set_property(_id, \"intensity\", 1.5)"),
            "got: {lua}"
        );
        assert_eq!(
            transpile("CREATE LIGHT \"Lamp\"").unwrap(),
            "create_object(\"Lamp\", \"light\", 0, 0, 0)"
        );
        assert!(
            transpile("CREATE LIGHT \"X\", LASER, 1.0").is_err(),
            "unknown light type"
        );
        assert!(
            transpile("CREATE LIGHT \"X\", POINT, 1.0, 2.0").is_err(),
            "too many args"
        );
    }

    #[test]
    fn move_and_set() {
        assert_eq!(
            transpile("MOVE hero, 10, 20").unwrap(),
            "move_object(hero, 10, 20, 0)"
        );
        assert_eq!(
            transpile("MOVE hero, 10, 20, 5").unwrap(),
            "move_object(hero, 10, 20, 5)"
        );
        assert_eq!(
            transpile("MOVE \"Player\", 10, 5").unwrap(),
            "move_object(\"Player\", 10, 5, 0)"
        );
        assert_eq!(
            transpile("SET hero, \"visible\", true").unwrap(),
            "set_property(hero, \"visible\", true)"
        );
    }

    #[test]
    fn draw_primitives_map_to_shared_lua_globals() {
        assert_eq!(
            transpile("DRAW RECT 10, 20, 30, 40, 1, 0.5, 0, 1").unwrap(),
            "draw_rect(10, 20, 30, 40, 1, 0.5, 0, 1)"
        );
        assert_eq!(
            transpile("DRAW CIRCLE 50, 60, 8, 0.2, 0.4, 0.8, 1").unwrap(),
            "draw_circle(50, 60, 8, 0.2, 0.4, 0.8, 1)"
        );
        assert_eq!(
            transpile("DRAW LINE 1, 2, 3, 4, 2, 0, 1, 0, 1").unwrap(),
            "draw_line(1, 2, 3, 4, 2, 0, 1, 0, 1)"
        );
        assert_eq!(
            transpile("DRAW BEZIER 0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1").unwrap(),
            "draw_cubic_bezier(0, 0, 10, 0, 10, 10, 20, 10, 2, 0.5, 0.25, 1, 1)"
        );
        assert!(transpile("DRAW CIRCLE 1, 2, 3").is_err());
        assert!(transpile("DRAW RECT 1, 2").is_err());
        assert!(transpile("DRAW BEZIER 0, 0, 1").is_err());
        assert!(transpile("ON START\nDRAW RECT 1, 2, 3, 4, 1, 1, 1, 1\nENDON").is_err());
    }

    #[test]
    fn plain_set_rejects_extra_arguments() {
        let error = transpile("SET \"Player\", \"visible\", FALSE, TRUE").unwrap_err();
        assert!(error.message.contains("exactly"));
    }

    #[test]
    fn set_physics_light_material_forms() {
        assert_eq!(
            transpile("SET PHYSICS \"Player\", \"mass\", 2.0").unwrap(),
            "set_property(\"Player\", \"mass\", 2.0)"
        );
        // Aliases canonicalise.
        assert_eq!(
            transpile("SET PHYSICS \"Crate\", \"bounce\", 0.2").unwrap(),
            "set_property(\"Crate\", \"restitution\", 0.2)"
        );
        assert_eq!(
            transpile("SET PHYSICS \"Crate\", \"static\", TRUE").unwrap(),
            "set_property(\"Crate\", \"is_static\", true)"
        );
        // Bare form.
        assert_eq!(
            transpile("SET PHYSICS hero, MASS 2.5").unwrap(),
            "set_property(hero, \"mass\", 2.5)"
        );
        assert_eq!(
            transpile("SET LIGHT \"Lamp\", \"range\", 10").unwrap(),
            "set_property(\"Lamp\", \"range\", 10)"
        );
        // Colour with three separate numbers joins into one string.
        assert_eq!(
            transpile("SET LIGHT \"Lamp\", \"colour\", 1.0, 0.9, 0.7").unwrap(),
            "set_property(\"Lamp\", \"colour\", \"1.0, 0.9, 0.7\")"
        );
        assert_eq!(
            transpile("SET MATERIAL \"Crate\", \"metallic\", 0.9").unwrap(),
            "set_property(\"Crate\", \"metallic\", 0.9)"
        );
        assert_eq!(
            transpile("SET MATERIAL \"Crate\", \"roughness\", 0.2").unwrap(),
            "set_property(\"Crate\", \"roughness\", 0.2)"
        );
    }

    #[test]
    fn set_quality_forms() {
        assert_eq!(
            transpile("SET QUALITY RAYTRACED").unwrap(),
            "set_quality(\"ray_traced\")"
        );
        assert_eq!(
            transpile("set quality pathtracing").unwrap(),
            "set_quality(\"full_path_tracing\")"
        );
        assert_eq!(
            transpile("SET QUALITY AUTO").unwrap(),
            "set_quality(\"auto\")"
        );
        assert_eq!(
            transpile("SET QUALITY RASTER").unwrap(),
            "set_quality(\"raster\")"
        );
        let err = transpile("SET QUALITY ULTRA").unwrap_err();
        assert!(err.message.contains("ULTRA"), "got: {err}");
        assert!(transpile("SET QUALITY").is_err());
        assert!(transpile("SET QUALITY AUTO EXTRA").is_err());
    }

    #[test]
    fn destroy_and_import() {
        assert_eq!(
            transpile("DESTROY \"Coin\"").unwrap(),
            "destroy_object(\"Coin\")"
        );
        assert_eq!(transpile("DESTROY hero").unwrap(), "destroy_object(hero)");
        assert!(transpile("DESTROY").is_err());
        assert_eq!(
            transpile("IMPORT GLB \"models/dragon.glb\", \"Dragon Boss\"").unwrap(),
            "import_glb(\"models/dragon.glb\", \"Dragon Boss\")"
        );
        assert_eq!(
            transpile("IMPORT GLB \"models/dragon.glb\"").unwrap(),
            "import_glb(\"models/dragon.glb\")"
        );
        assert!(transpile("IMPORT SOUND \"x.wav\"").is_err());
    }

    #[test]
    fn function_endfunction_return() {
        let lua = transpile("FUNCTION add(a, b)\n  RETURN a + b\nENDFUNCTION").unwrap();
        assert_eq!(lua, "function add(a, b)\n    return a + b\nend");
        let lua = transpile("FUNCTION greet()\n  PRINT \"hi\"\n  RETURN\nENDFUNCTION").unwrap();
        assert!(lua.contains("function greet()"), "got: {lua}");
        assert!(lua.contains("return"), "got: {lua}");
        // Top-level RETURN is a safe chunk return.
        assert_eq!(transpile("RETURN 5").unwrap(), "do return end");
        assert!(transpile("ENDFUNCTION").is_err());
        assert!(transpile("FUNCTION bad-name()").is_err());
        assert!(
            transpile("FUNCTION f()\nFUNCTION g()\nENDFUNCTION\nENDFUNCTION").is_err(),
            "nested functions rejected"
        );
        assert!(
            transpile("FUNCTION f()\nPRINT 1").is_err(),
            "unclosed FUNCTION"
        );
    }
    #[test]
    fn function_names_and_parameters_reject_lua_reserved_words_with_source_line() {
        assert_eq!(
            transpile("REM header\nFUNCTION end()"),
            Err(BasicError {
                line: 2,
                message: "FUNCTION needs a name and parameters (e.g. FUNCTION add(a, b))"
                    .to_string(),
            })
        );
        assert_eq!(
            transpile("FUNCTION f(end)"),
            Err(BasicError {
                line: 1,
                message: "FUNCTION needs a name and parameters (e.g. FUNCTION add(a, b))"
                    .to_string(),
            })
        );
        // Basic keywords not reserved by Lua remain valid identifiers.
        assert!(transpile("FUNCTION endif(endif)\nENDFUNCTION").is_ok());
        // Lua keywords are case-sensitive, so capitalized spellings
        // remain valid identifiers in the emitted Lua code.
        assert!(transpile("FUNCTION End(End)\nENDFUNCTION").is_ok());
    }

    #[test]
    fn stop_halts_like_end() {
        assert_eq!(transpile("STOP").unwrap(), "do return end");
        assert_eq!(transpile("END").unwrap(), "do return end");
    }

    #[test]
    fn on_endon_event_block() {
        let basic = "ON COLLISION \"Player\", \"Coin\"\n  IF VISIBLE \"Coin\" THEN\n    ADD SCORE 10\n    PLAY SOUND \"sounds/coin.wav\"\n    DESTROY \"Coin\"\n  ENDIF\nENDON";
        let lua = transpile(basic).unwrap();
        assert_eq!(
            lua,
            "--\n\
             --\n\
             add_event_row(\"on_collision\", \"is_visible\", \"add_score\", \"Player,Coin\", \"Coin\", nil, \"10\")\n\
             add_event_row(\"on_collision\", \"is_visible\", \"play_sound\", \"Player,Coin\", \"Coin\", nil, \"sounds/coin.wav\")\n\
             add_event_row(\"on_collision\", \"is_visible\", \"destroy_object\", \"Player,Coin\", \"Coin\", \"Coin\", nil)\n\
             --\n\
             --"
        );
        assert_eq!(lua.split('\n').count(), basic.lines().count());
    }

    #[test]
    fn on_triggers_and_conditions() {
        // No IF -> condition is "always".
        let lua = transpile("ON START\n  ADD SCORE 1\nENDON").unwrap();
        assert!(
            lua.contains(
                "add_event_row(\"on_start\", \"always\", \"add_score\", nil, nil, nil, \"1\")"
            ),
            "got: {lua}"
        );
        let lua = transpile("EVERY FRAME\n  MOVE \"Player\", 1, 0\nENDON").unwrap();
        assert!(lua.contains("add_event_row(\"every_frame\", \"always\", \"move_to\", nil, nil, \"Player\", \"1, 0\")"), "got: {lua}");
        let lua = transpile("ON KEY \"Space\"\n  IF ALWAYS THEN\n    PRINT \"x\"\n  ENDIF\nENDON")
            .is_err();
        assert!(lua, "PRINT is not an event action");
        let lua = transpile("ON CLICK \"Button\"\n  IF SCORE > 5 THEN\n    SET \"Player\", \"visible\", FALSE\n  ENDIF\nENDON").unwrap();
        assert!(lua.contains("add_event_row(\"on_click\", \"score_greater_than\", \"set_property\", \"Button\", \"5\", \"Player\", \"visible=false\")"), "got: {lua}");
    }

    #[test]
    fn score_event_condition_requires_greater_than_and_finite_number() {
        for condition in [
            "SCORE < 5",
            "SCORE >= 5",
            "SCORE",
            "SCORE 5",
            "SCORE >",
            "SCORE > NaN",
            "SCORELESS > 5",
        ] {
            let basic = format!("ON START\nIF {condition} THEN\nADD SCORE 1\nENDIF\nENDON");
            assert!(
                transpile(&basic).is_err(),
                "invalid event condition was accepted: {condition}"
            );
        }

        let compact = transpile("ON START\nIF SCORE>5.5 THEN\nADD SCORE 1\nENDIF\nENDON")
            .expect("the documented operator may touch SCORE");
        assert!(compact.contains("\"score_greater_than\""));
        assert!(compact.contains("\"5.5\""));
    }

    #[test]
    fn on_block_errors() {
        assert!(transpile("ENDON").is_err());
        assert!(transpile("ON START\nADD SCORE 1").is_err(), "unclosed ON");
        assert!(transpile("ON START\nADD SCORE 1\nENDON\nENDON").is_err());
        assert!(transpile("ON BOGUS\nADD SCORE 1\nENDON").is_err());
        assert!(
            transpile(
                "ON START\nIF VISIBLE \"x\" THEN\nIF ALWAYS THEN\nADD SCORE 1\nENDIF\nENDIF\nENDON"
            )
            .is_err(),
            "nested IF"
        );
        assert!(
            transpile("ON START\nADD SCORE 1\nENDIF\nENDON").is_err(),
            "ENDIF without event IF"
        );
        assert!(
            transpile("ON START\nELSE\nADD SCORE 1\nENDON").is_err(),
            "ELSE in event"
        );
        assert!(transpile("ON START\nENDON").is_err(), "empty ON block");
        assert!(
            transpile("ON START\nON CLICK \"x\"\nADD SCORE 1\nENDON\nENDON").is_err(),
            "nested ON"
        );
        assert!(
            transpile("PLAY SOUND \"x.wav\"").is_err(),
            "PLAY outside event"
        );
        assert!(transpile("ADD SCORE 5").is_err(), "ADD outside event");
        assert!(
            transpile("ON START\nPLAY MUSIC \"x\"\nENDON").is_err(),
            "PLAY MUSIC not supported"
        );
        assert!(
            transpile("ON START\nIF HEALTHY THEN\nADD SCORE 1\nENDIF\nENDON").is_err(),
            "unknown condition"
        );
        assert!(
            transpile("ON START\nPRINT \"hi\"\nENDON").is_err(),
            "PRINT in event"
        );
    }

    #[test]
    fn bind_unbind_reset_list_controls() {
        assert_eq!(
            transpile("BIND \"jump\", \"Space\"").unwrap(),
            "bind_control(\"jump\", \"Space\")"
        );
        assert_eq!(
            transpile("BIND ADD \"jump\", \"Pad A\"").unwrap(),
            "bind_control_add(\"jump\", \"Pad A\")"
        );
        assert_eq!(
            transpile("UNBIND \"jump\"").unwrap(),
            "unbind_control(\"jump\")"
        );
        assert_eq!(transpile("RESET CONTROLS").unwrap(), "reset_controls()");
        assert_eq!(transpile("LIST CONTROLS").unwrap(), "list_controls()");
        assert!(transpile("BIND \"jump\"").is_err(), "BIND needs two args");
        assert!(transpile("RESET").is_err());
        assert!(transpile("LIST").is_err());
        assert!(transpile("UNBIND").is_err());
    }

    #[test]
    fn nested_blocks_indent() {
        let lua = transpile("FOR i = 1 TO 2\n  IF i = 1 THEN\n    PRINT i\n  ENDIF\nNEXT").unwrap();
        assert_eq!(
            lua,
            "for i = 1, 2 do\n    if i == 1 then\n        print(i)\n    end\nend"
        );
    }

    #[test]
    fn unmatched_blocks_are_errors() {
        assert!(transpile("ENDIF").is_err());
        assert!(transpile("NEXT").is_err());
        assert!(transpile("WEND").is_err());
        assert!(transpile("IF x = 1 THEN").is_err(), "unclosed IF");
        assert!(transpile("FOR i = 1 TO 3").is_err(), "unclosed FOR");
        assert!(transpile("CREATE WIDGET \"x\"").is_err());
        assert!(transpile("FOR = 1 TO 3").is_err());
    }

    #[test]
    fn end_returns_from_chunk() {
        assert_eq!(transpile("END").unwrap(), "do return end");
    }
}
