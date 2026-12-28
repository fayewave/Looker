//! Source code in the text editor: one table-driven lexer for the C family and the scripting
//! languages (`Spec`: comment markers, quote kinds, keywords, and a few switches for what each language does
//! differently), plus small ones of their own for Batch and CSS. Like syntax.rs's data lexers it works a line at a
//! time from the state the line before left (inside a block comment, a multi-line string, a Rust raw string).
//!
//! It also notes strings left open on a line where the language doesn't let them run on (`issues`), which the
//! bracket check (`syntax::check_code`) reports.

use crate::syntax::{Span, State, Tok};

pub struct Quote {
    open: &'static str,
    close: &'static str,
    /// Runs on over line breaks.
    multi: bool,
    esc: Option<u8>,
    /// A doubled closing quote is a quote inside (SQL's '', C#'s @"").
    double: bool,
}

const fn q(open: &'static str, close: &'static str, multi: bool, esc: Option<u8>, double: bool) -> Quote {
    Quote { open, close, multi, esc, double }
}

const BS: Option<u8> = Some(b'\\');

pub struct Spec {
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    /// Block comments nest (Rust, Swift, Kotlin).
    nest: bool,
    /// In order: the longest first where one starts another.
    quotes: &'static [Quote],
    keywords: &'static [&'static str],
    types: &'static [&'static str],
    lits: &'static [&'static str],
    /// Words are case-insensitive (SQL, PowerShell).
    fold: bool,
    /// # directives at a line's start (C, C++, C#, shaders).
    preproc: bool,
    /// @decorators and @annotations.
    at: bool,
    /// $variables (shells, PHP).
    dollar: bool,
    /// '#' starts a comment only after a space (shells: `$#`, `a#b`).
    hash_space: bool,
    /// Words may hold dashes (PowerShell's Get-ChildItem, shell commands).
    dash: bool,
    /// Capitalised words are types.
    upper_types: bool,
    /// Letters that may prefix a string (Python's r, b, f).
    prefixes: &'static str,
    rust: bool,
    /// JavaScript: regex literals, `$` in names.
    js: bool,
    ps: bool,
    /// C and C++: names ending in _t are types, ' separates digits.
    c: bool,
    /// C#: raw strings, three quotes or more (with $s before them).
    cs: bool,
    /// Lua: [[ ]] and [==[ ]==] strings, and --[[ ]] comments.
    lua: bool,
    /// Ruby: regexes, %w() and the like, heredocs, =begin comments.
    ruby: bool,
    /// PHP: ?> ends the code; heredocs.
    php: bool,
    /// Shells: heredocs.
    shell: bool,
    /// SQL: [names in brackets].
    sql: bool,
    /// Outside strings, what makes the character after it plain (a shell's \', PowerShell's `").
    bare_esc: Option<u8>,
}

// --- The languages ------------------------------------------------------------------------------------

const C_QUOTES: &[Quote] = &[q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)];
const C_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern", "for", "goto", "if", "inline", "register", "restrict", "return", "sizeof", "static", "struct", "switch",
    "typedef", "union", "volatile", "while", "_Alignas", "_Alignof", "_Atomic", "_Generic", "_Noreturn", "_Static_assert", "_Thread_local", "alignas", "alignof", "static_assert", "thread_local", "typeof",
    "constexpr",
];
const C_TYPES: &[&str] = &["void", "char", "short", "int", "long", "float", "double", "signed", "unsigned", "bool", "_Bool", "size_t", "wchar_t", "FILE"];
const C_LITS: &[&str] = &["NULL", "true", "false", "nullptr", "this"];

pub static C: Spec = Spec { line: &["//"], block: Some(("/*", "*/")), quotes: C_QUOTES, keywords: C_KEYWORDS, types: C_TYPES, lits: C_LITS, preproc: true, c: true, prefixes: "LuU8", ..SPEC };

const CPP_KEYWORDS: &[&str] = &[
    "auto", "break", "case", "catch", "class", "const", "consteval", "constexpr", "constinit", "const_cast", "continue", "co_await", "co_return", "co_yield", "decltype", "default", "delete", "do",
    "dynamic_cast", "else", "enum", "explicit", "export", "extern", "final", "for", "friend", "goto", "if", "inline", "mutable", "namespace", "new", "noexcept", "operator", "override", "private",
    "protected", "public", "register", "reinterpret_cast", "requires", "return", "sizeof", "static", "static_assert", "static_cast", "struct", "switch", "template", "throw", "try", "typedef",
    "typeid", "typename", "union", "using", "virtual", "volatile", "while", "concept", "module", "import", "alignas", "alignof", "thread_local",
];
const CPP_TYPES: &[&str] = &["void", "char", "char8_t", "char16_t", "char32_t", "wchar_t", "short", "int", "long", "float", "double", "signed", "unsigned", "bool", "size_t", "auto"];

pub static CPP: Spec = Spec { line: &["//"], block: Some(("/*", "*/")), quotes: C_QUOTES, keywords: CPP_KEYWORDS, types: CPP_TYPES, lits: C_LITS, preproc: true, c: true, upper_types: true, prefixes: "LuU8", ..SPEC };

const SHADER_TYPES: &[&str] = &[
    "void", "bool", "int", "uint", "half", "float", "double", "dword", "min16float", "float2", "float3", "float4", "float2x2", "float3x3", "float4x4", "float3x4", "float4x3", "half2", "half3",
    "half4", "int2", "int3", "int4", "uint2", "uint3", "uint4", "bool2", "bool3", "bool4", "vec2", "vec3", "vec4", "ivec2", "ivec3", "ivec4", "uvec2", "uvec3", "uvec4", "bvec2", "bvec3", "bvec4",
    "mat2", "mat3", "mat4", "dmat4", "sampler", "sampler1D", "sampler2D", "sampler3D", "samplerCube", "sampler2DShadow", "SamplerState", "SamplerComparisonState", "Texture1D", "Texture2D",
    "Texture3D", "TextureCube", "Texture2DArray", "RWTexture2D", "Buffer", "RWBuffer", "StructuredBuffer", "RWStructuredBuffer", "ByteAddressBuffer", "cbuffer", "tbuffer",
];
const SHADER_KEYWORDS: &[&str] = &[
    "break", "case", "const", "continue", "default", "discard", "do", "else", "for", "if", "in", "inout", "out", "return", "static", "struct", "switch", "uniform", "varying", "attribute", "layout",
    "precision", "highp", "mediump", "lowp", "while", "register", "packoffset", "groupshared", "row_major", "column_major", "nointerpolation", "linear", "centroid", "flat", "smooth", "typedef",
    "inline", "extern", "volatile", "shared", "buffer", "invariant",
];

pub static SHADER: Spec = Spec { line: &["//"], block: Some(("/*", "*/")), quotes: C_QUOTES, keywords: SHADER_KEYWORDS, types: SHADER_TYPES, lits: &["true", "false"], preproc: true, upper_types: true, ..SPEC };

pub static CSHARP: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: &[q("$@\"", "\"", true, None, true), q("@$\"", "\"", true, None, true), q("@\"", "\"", true, None, true), q("$\"", "\"", false, BS, false), q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &[
        "abstract", "as", "async", "await", "break", "case", "catch", "checked", "class", "const", "continue", "default", "delegate", "do", "else", "enum", "event", "explicit", "extern", "finally",
        "fixed", "for", "foreach", "get", "goto", "if", "implicit", "in", "init", "interface", "internal", "is", "lock", "namespace", "new", "operator", "out", "override", "params", "partial", "private",
        "protected", "public", "readonly", "record", "ref", "required", "return", "sealed", "set", "sizeof", "stackalloc", "static", "struct", "switch", "throw", "try", "typeof", "unchecked", "unsafe",
        "using", "value", "virtual", "volatile", "when", "where", "while", "yield", "with", "file", "global", "nameof", "var", "dynamic", "and", "or", "not",
    ],
    types: &["bool", "byte", "sbyte", "char", "decimal", "double", "float", "int", "uint", "nint", "nuint", "long", "ulong", "short", "ushort", "object", "string", "void"],
    lits: &["true", "false", "null", "this", "base"],
    cs: true,
    preproc: true,
    upper_types: true,
    ..SPEC
};

pub static JAVA: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: &[q("\"\"\"", "\"\"\"", true, BS, false), q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &[
        "abstract", "assert", "break", "case", "catch", "class", "const", "continue", "default", "do", "else", "enum", "extends", "final", "finally", "for", "goto", "if", "implements", "import",
        "instanceof", "interface", "native", "new", "package", "permits", "private", "protected", "public", "record", "return", "sealed", "static", "strictfp", "super", "switch", "synchronized",
        "throw", "throws", "transient", "try", "var", "volatile", "while", "yield", "non-sealed",
    ],
    types: &["boolean", "byte", "char", "double", "float", "int", "long", "short", "void"],
    lits: &["true", "false", "null", "this"],
    at: true,
    upper_types: true,
    ..SPEC
};

pub static KOTLIN: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    nest: true,
    quotes: &[q("\"\"\"", "\"\"\"", true, None, false), q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &[
        "abstract", "actual", "annotation", "as", "break", "by", "catch", "class", "companion", "const", "constructor", "continue", "crossinline", "data", "do", "else", "enum", "expect", "external",
        "final", "finally", "for", "fun", "get", "if", "import", "in", "infix", "init", "inline", "inner", "interface", "internal", "is", "lateinit", "noinline", "object", "open", "operator", "out",
        "override", "package", "private", "protected", "public", "reified", "return", "sealed", "set", "super", "suspend", "tailrec", "throw", "try", "typealias", "val", "value", "var", "vararg",
        "when", "where", "while",
    ],
    types: &[],
    lits: &["true", "false", "null", "this", "it"],
    at: true,
    upper_types: true,
    ..SPEC
};

pub static SWIFT: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    nest: true,
    quotes: &[q("\"\"\"", "\"\"\"", true, BS, false), q("\"", "\"", false, BS, false)],
    keywords: &[
        "actor", "any", "as", "associatedtype", "async", "await", "break", "case", "catch", "class", "continue", "convenience", "default", "defer", "deinit", "do", "dynamic", "else", "enum",
        "extension", "fallthrough", "fileprivate", "final", "for", "func", "get", "guard", "if", "import", "in", "indirect", "init", "inout", "internal", "is", "lazy", "let", "mutating", "nonisolated",
        "open", "operator", "override", "precedencegroup", "private", "protocol", "public", "repeat", "required", "rethrows", "return", "set", "some", "static", "struct", "subscript", "super",
        "switch", "throw", "throws", "try", "typealias", "unowned", "var", "weak", "where", "while", "willSet", "didSet",
    ],
    types: &[],
    lits: &["true", "false", "nil", "self", "Self"],
    at: true,
    upper_types: true,
    ..SPEC
};

pub static GO: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: &[q("`", "`", true, None, false), q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &[
        "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range", "return",
        "select", "struct", "switch", "type", "var",
    ],
    types: &[
        "bool", "byte", "complex64", "complex128", "error", "float32", "float64", "int", "int8", "int16", "int32", "int64", "rune", "string", "uint", "uint8", "uint16", "uint32", "uint64", "uintptr",
        "any", "comparable",
    ],
    lits: &["true", "false", "nil", "iota"],
    ..SPEC
};

pub static RUST: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    nest: true,
    quotes: &[q("\"", "\"", true, BS, false)],
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
        "return", "static", "struct", "super", "trait", "type", "union", "unsafe", "use", "where", "while", "yield", "macro_rules", "gen", "try",
    ],
    types: &["bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128", "isize", "f32", "f64"],
    lits: &["true", "false", "self", "Self", "None", "Some", "Ok", "Err"],
    prefixes: "bc",
    upper_types: true,
    rust: true,
    ..SPEC
};

pub static PYTHON: Spec = Spec {
    line: &["#"],
    quotes: &[q("\"\"\"", "\"\"\"", true, BS, false), q("'''", "'''", true, BS, false), q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
        "nonlocal", "not", "or", "pass", "raise", "return", "try", "while", "with", "yield", "match", "case", "type",
    ],
    types: &["int", "float", "complex", "str", "bytes", "bytearray", "bool", "list", "dict", "set", "frozenset", "tuple", "object", "range"],
    lits: &["True", "False", "None", "self", "cls", "NotImplemented", "Ellipsis"],
    at: true,
    upper_types: true,
    prefixes: "rRbBfFuUtT",
    ..SPEC
};

const JS_KEYWORDS: &[&str] = &[
    "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do", "else", "export", "extends", "finally", "for", "from", "function", "get", "if",
    "import", "in", "instanceof", "let", "new", "of", "return", "set", "static", "super", "switch", "throw", "try", "typeof", "var", "void", "while", "with", "yield", "as",
];
/// Template strings (`) aren't here: `lex` follows their ${...} and the templates nested in those itself.
const JS_QUOTES: &[Quote] = &[q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)];

pub static JAVASCRIPT: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: JS_QUOTES,
    keywords: JS_KEYWORDS,
    lits: &["true", "false", "null", "undefined", "NaN", "Infinity", "this", "arguments"],
    at: true,
    upper_types: true,
    js: true,
    ..SPEC
};

pub static TYPESCRIPT: Spec = Spec {
    line: &["//"],
    block: Some(("/*", "*/")),
    quotes: JS_QUOTES,
    keywords: &[
        "abstract", "accessor", "as", "asserts", "async", "await", "break", "case", "catch", "class", "const", "constructor", "continue", "debugger", "declare", "default", "delete", "do", "else",
        "enum", "export", "extends", "finally", "for", "from", "function", "get", "if", "implements", "import", "in", "infer", "instanceof", "interface", "is", "keyof", "let", "module", "namespace",
        "new", "of", "override", "private", "protected", "public", "readonly", "return", "satisfies", "set", "static", "super", "switch", "throw", "try", "type", "typeof", "var", "void", "while",
        "with", "yield",
    ],
    types: &["string", "number", "boolean", "any", "unknown", "never", "object", "symbol", "bigint"],
    lits: &["true", "false", "null", "undefined", "NaN", "Infinity", "this"],
    at: true,
    upper_types: true,
    js: true,
    ..SPEC
};

pub static PHP: Spec = Spec {
    line: &["//", "#"],
    block: Some(("/*", "*/")),
    quotes: &[q("\"", "\"", true, BS, false), q("'", "'", true, BS, false)],
    keywords: &[
        "abstract", "and", "as", "break", "callable", "case", "catch", "class", "clone", "const", "continue", "declare", "default", "do", "echo", "else", "elseif", "empty", "enddeclare", "endfor",
        "endforeach", "endif", "endswitch", "endwhile", "enum", "extends", "final", "finally", "fn", "for", "foreach", "function", "global", "goto", "if", "implements", "include", "include_once",
        "instanceof", "insteadof", "interface", "isset", "list", "match", "namespace", "new", "or", "print", "private", "protected", "public", "readonly", "require", "require_once", "return",
        "static", "switch", "throw", "trait", "try", "unset", "use", "var", "while", "xor", "yield",
    ],
    types: &["int", "float", "string", "bool", "array", "object", "mixed", "void", "never", "iterable"],
    lits: &["true", "false", "null", "TRUE", "FALSE", "NULL"],
    php: true,
    dollar: true,
    upper_types: true,
    ..SPEC
};

pub static LUA: Spec = Spec {
    line: &["--"],
    lua: true,
    quotes: &[q("\"", "\"", false, BS, false), q("'", "'", false, BS, false)],
    keywords: &["and", "break", "do", "else", "elseif", "end", "for", "function", "goto", "if", "in", "local", "not", "or", "repeat", "return", "then", "until", "while"],
    lits: &["true", "false", "nil", "self"],
    ..SPEC
};

pub static RUBY: Spec = Spec {
    line: &["#"],
    quotes: &[q("\"", "\"", true, BS, false), q("'", "'", true, BS, false)],
    keywords: &[
        "alias", "and", "begin", "break", "case", "class", "def", "defined?", "do", "else", "elsif", "end", "ensure", "for", "if", "in", "module", "next", "not", "or", "redo", "rescue", "retry",
        "return", "super", "then", "undef", "unless", "until", "when", "while", "yield", "require", "require_relative", "attr_reader", "attr_writer", "attr_accessor", "private", "protected", "public",
    ],
    lits: &["true", "false", "nil", "self"],
    ruby: true,
    at: true,
    upper_types: true,
    ..SPEC
};

pub static SHELL: Spec = Spec {
    line: &["#"],
    quotes: &[q("$'", "'", true, BS, false), q("\"", "\"", true, BS, false), q("'", "'", true, None, false), q("`", "`", true, BS, false)],
    shell: true,
    bare_esc: BS,
    keywords: &[
        "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac", "in", "function", "select", "return", "local", "export", "readonly", "declare", "unset", "shift",
        "break", "continue", "exit", "source", "alias", "eval", "exec", "set", "trap",
    ],
    lits: &["true", "false"],
    dollar: true,
    hash_space: true,
    dash: true,
    ..SPEC
};

pub static POWERSHELL: Spec = Spec {
    line: &["#"],
    block: Some(("<#", "#>")),
    quotes: &[q("@\"", "\"@", true, None, false), q("@'", "'@", true, None, false), q("\"", "\"", true, Some(b'`'), false), q("'", "'", true, None, true)],
    keywords: &[
        "begin", "break", "catch", "class", "continue", "data", "define", "do", "dynamicparam", "else", "elseif", "end", "enum", "exit", "filter", "finally", "for", "foreach", "from", "function",
        "hidden", "if", "in", "param", "process", "return", "static", "switch", "throw", "trap", "try", "until", "using", "var", "while", "workflow", "-eq", "-ne", "-gt", "-ge", "-lt", "-le", "-like",
        "-notlike", "-match", "-notmatch", "-contains", "-notcontains", "-in", "-notin", "-replace", "-split", "-join", "-and", "-or", "-not", "-xor", "-band", "-bor", "-is", "-isnot", "-as", "-f",
        "-ceq", "-cne", "-ieq", "-cmatch", "-imatch", "-creplace", "-ireplace", "-shl", "-shr",
    ],
    lits: &["true", "false", "null"],
    fold: true,
    dollar: true,
    dash: true,
    ps: true,
    bare_esc: Some(b'`'),
    ..SPEC
};

pub static SQL: Spec = SQL_SPEC;

/// SQL whose strings take \' (MySQL's); the standard's don't.
pub static SQL_ESCAPED: Spec = Spec { quotes: &[q("'", "'", true, BS, true), q("\"", "\"", true, BS, true), q("`", "`", true, None, false)], ..SQL_SPEC };

const SQL_SPEC: Spec = Spec {
    line: &["--"],
    block: Some(("/*", "*/")),
    sql: true,
    quotes: &[q("'", "'", true, None, true), q("\"", "\"", true, None, true), q("`", "`", true, None, false)],
    keywords: &[
        "add", "all", "alter", "and", "any", "as", "asc", "begin", "between", "by", "case", "cascade", "check", "column", "commit", "constraint", "create", "cross", "database", "default", "delete",
        "desc", "distinct", "drop", "else", "end", "except", "exec", "exists", "foreign", "from", "full", "function", "grant", "group", "having", "if", "in", "index", "inner", "insert", "intersect",
        "into", "is", "join", "key", "left", "like", "limit", "not", "of", "offset", "on", "or", "order", "outer", "over", "partition", "primary", "procedure", "references", "replace", "return",
        "returns", "revoke", "right", "rollback", "select", "set", "table", "then", "top", "transaction", "trigger", "truncate", "union", "unique", "update", "use", "using", "values", "view",
        "when", "where", "with", "window", "declare", "go", "pragma", "autoincrement", "returning", "conflict", "do", "nothing", "temporary", "temp", "materialized", "recursive",
    ],
    types: &[
        "int", "integer", "smallint", "bigint", "tinyint", "decimal", "numeric", "float", "real", "double", "char", "varchar", "nchar", "nvarchar", "text", "blob", "date", "time", "datetime",
        "timestamp", "boolean", "bool", "uuid", "json", "jsonb", "serial", "bit", "money", "binary", "varbinary", "interval",
    ],
    lits: &["null", "true", "false"],
    fold: true,
    ..SPEC
};

/// Nothing set: the base the languages fill in.
const SPEC: Spec = Spec {
    line: &[],
    block: None,
    nest: false,
    quotes: &[],
    keywords: &[],
    types: &[],
    lits: &[],
    fold: false,
    preproc: false,
    at: false,
    dollar: false,
    hash_space: false,
    dash: false,
    upper_types: false,
    prefixes: "",
    rust: false,
    js: false,
    ps: false,
    c: false,
    cs: false,
    lua: false,
    ruby: false,
    php: false,
    shell: false,
    sql: false,
    bare_esc: None,
};

// --- Helpers ------------------------------------------------------------------------------------------

fn at(u: &[u16], i: usize, c: u8) -> bool {
    u.get(i) == Some(&(c as u16))
}

fn starts(u: &[u16], i: usize, s: &str) -> bool {
    let b = s.as_bytes();
    i + b.len() <= u.len() && b.iter().enumerate().all(|(k, &c)| u[i + k] == c as u16)
}

fn starts_fold(u: &[u16], i: usize, s: &str) -> bool {
    let b = s.as_bytes();
    i + b.len() <= u.len() && b.iter().enumerate().all(|(k, &c)| u[i + k] < 128 && (u[i + k] as u8).eq_ignore_ascii_case(&c))
}

fn ws(c: u16) -> bool {
    c == b' ' as u16 || c == b'\t' as u16 || c == b'\r' as u16
}

fn digit(c: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&c)
}

fn alpha(c: u16) -> bool {
    (b'a' as u16..=b'z' as u16).contains(&c) || (b'A' as u16..=b'Z' as u16).contains(&c)
}

fn word_char(c: u16) -> bool {
    alpha(c) || digit(c) || c == b'_' as u16 || c > 127
}

fn push(out: &mut Vec<Span>, a: usize, b: usize, tok: Tok) {
    if b > a {
        out.push(Span { a, b, tok });
    }
}

fn skip_ws(u: &[u16], mut i: usize) -> usize {
    while i < u.len() && ws(u[i]) {
        i += 1;
    }
    i
}

const K_COMMENT: State = 1;
const K_STR: State = 2;
const K_RAW: State = 3;
/// JavaScript inside a template string: bit 4 says in its text (else in a ${...}), bits 5-7 how many ${...} are
/// open, then each one's brace depth in 4 bits from bit 8.
const K_TPL: State = 4;

/// Inside a C++ raw string, R"delim( ... )delim": the delimiter's length from bit 8 (it isn't kept: any `)`, that
/// many characters and a `"` end it).
const K_CPP_RAW: State = 5;
/// Inside an #if 0: how many #ifs deep from bit 8.
const K_SKIP: State = 6;
/// Inside a C# raw string: how many quotes end it, from bit 8.
const K_CS_RAW: State = 7;
/// Inside a comment in a template string's ${...}: the rest as `K_TPL`.
const K_TPL_COMMENT: State = 8;
/// Inside Lua's long brackets: bit 4 for a comment (else a string), how many =s from bit 8.
const K_LUA: State = 9;
/// Inside a heredoc: bit 4 when its end may have tabs before it (<<-), the end word's hash from bit 5.
const K_HEREDOC: State = 10;
/// Inside Ruby's =begin ... =end.
const K_RB_DOC: State = 11;

/// Past Lua's long opening bracket at `i` ([[, [=[, [==[), and how many =s it has.
fn lua_open(u: &[u16], i: usize) -> Option<(usize, usize)> {
    if !at(u, i, b'[') {
        return None;
    }
    let eq = u[i + 1..].iter().take_while(|&&c| c == b'=' as u16).count();
    at(u, i + 1 + eq, b'[').then_some((i + 2 + eq, eq))
}

fn lua_close(u: &[u16], from: usize, eq: usize) -> Option<usize> {
    (from..u.len()).find(|&j| at(u, j, b']') && at(u, j + 1 + eq, b']') && u[j + 1..j + 1 + eq].iter().all(|&c| c == b'=' as u16)).map(|j| j + 2 + eq)
}

/// Past the end of a C# raw string of `quotes` quotes.
fn cs_raw_end(u: &[u16], from: usize, quotes: usize) -> Option<usize> {
    let mut j = from;
    while j < u.len() {
        let run = u[j..].iter().take_while(|&&c| c == b'"' as u16).count();
        if run >= quotes {
            return Some(j + run);
        }
        j += run.max(1);
    }
    None
}

/// A heredoc's end word, as much as a state holds.
fn word_hash(w: &[u16]) -> State {
    w.iter().fold(0x811C_9DC5u32, |h, &c| (h ^ c as u32).wrapping_mul(0x0100_0193)) & 0xF_FFFF
}

/// The heredoc that `<<` at `i` starts: past its word, and the state its lines are in.
fn heredoc(s: &Spec, u: &[u16], i: usize) -> Option<(usize, State)> {
    let mut p = i + 2;
    let mut tabs = false;
    if s.php {
        if !at(u, p, b'<') {
            return None;
        }
        p = skip_ws(u, p + 1);
    } else if at(u, p, b'<') {
        return None;
    } else if s.shell {
        // (1 << n) shifts.
        let last = |pat: &str| (0..i).rev().find(|&j| starts(u, j, pat));
        if last("((").is_some_and(|a| last("))").is_none_or(|b| b < a)) {
            return None;
        }
        if at(u, p, b'-') {
            tabs = true;
            p += 1;
        }
        p = skip_ws(u, p);
        if at(u, p, b'\\') {
            p += 1;
        }
    } else if at(u, p, b'~') || at(u, p, b'-') {
        p += 1;
    } else if !(u.get(p).is_some_and(|&c| (b'A' as u16..=b'Z' as u16).contains(&c)) && (i == 0 || ws(u[i - 1]) || b"(=,".iter().any(|&x| u[i - 1] == x as u16))) {
        // (a << b appends.)
        return None;
    }
    let first = *u.get(p)?;
    let (a, b, e) = if first == b'"' as u16 || first == b'\'' as u16 {
        let b = (p + 1..u.len()).find(|&j| u[j] == first)?;
        (p + 1, b, b + 1)
    } else {
        let len = u[p..].iter().take_while(|&&c| word_char(c) || (s.shell && (c == b'-' as u16 || c == b'.' as u16))).count();
        (p, p + len, p + len)
    };
    (b > a && !digit(u[a])).then(|| (e, K_HEREDOC | ((tabs as State) << 4) | (word_hash(&u[a..b]) << 5)))
}

/// A heredoc's line that ends it: where its word is.
fn heredoc_end(s: &Spec, u: &[u16], st: State) -> Option<(usize, usize)> {
    let a = if s.shell {
        if st & 0x10 != 0 { u.iter().take_while(|&&c| c == b'\t' as u16).count() } else { 0 }
    } else {
        skip_ws(u, 0)
    };
    let e = if s.shell { u.len() } else { a + u[a..].iter().take_while(|&&c| word_char(c)).count() };
    (e > a && word_hash(&u[a..e]) == st >> 5).then_some((a, e))
}

/// The word before `i` (past spaces) is a name.
fn after_name(u: &[u16], i: usize) -> bool {
    let e = u[..i].iter().rposition(|&c| !ws(c)).map_or(0, |k| k + 1);
    let a = u[..e].iter().rposition(|&c| !word_char(c)).map_or(0, |k| k + 1);
    a < e && !digit(u[a])
}

/// A C# or C condition that's never true: `0` or `false` alone.
fn never(u: &[u16], from: usize) -> bool {
    let a = skip_ws(u, from);
    let e = a + u[a..].iter().take_while(|&&c| word_char(c)).count();
    let rest = skip_ws(u, e);
    (word_eq(&u[a..e], "0", false) || word_eq(&u[a..e], "false", false)) && (rest == u.len() || starts(u, rest, "//") || starts(u, rest, "/*"))
}

/// Past a C++ raw string's end from `from`: `)`, `delim` characters, `"`.
fn cpp_raw_end(u: &[u16], from: usize, delim: usize) -> Option<usize> {
    (from..u.len()).find(|&j| at(u, j, b')') && at(u, j + 1 + delim, b'"') && !u[j + 1..j + 1 + delim].iter().any(|&c| ws(c) || c == b')' as u16)).map(|j| j + 2 + delim)
}

fn tpl_state(in_text: bool, tpl: &[u8]) -> State {
    let mut st = K_TPL | ((in_text as State) << 4) | ((tpl.len().min(5) as State) << 5);
    for (k, &d) in tpl.iter().take(5).enumerate() {
        st |= (d.min(15) as State) << (8 + 4 * k);
    }
    st
}

/// Why a state is open at a file's end: a comment or a string (for the check's message).
pub fn open_kind(st: State) -> Option<&'static str> {
    match st & 0xF {
        K_COMMENT | K_TPL_COMMENT | K_RB_DOC => Some("comment"),
        K_LUA if st & 0x10 != 0 => Some("comment"),
        K_STR | K_RAW | K_TPL | K_CPP_RAW | K_CS_RAW | K_LUA | K_HEREDOC => Some("string"),
        _ => None,
    }
}

/// Past a string's closing quote, from `from` (inside it).
fn close_of(u: &[u16], from: usize, q: &Quote) -> Option<usize> {
    let mut j = from;
    let n = q.close.len();
    while j < u.len() {
        if q.esc.is_some_and(|e| u[j] == e as u16) {
            j += 2;
            continue;
        }
        if starts(u, j, q.close) {
            if q.double && starts(u, j + n, q.close) {
                j += 2 * n;
                continue;
            }
            return Some(j + n);
        }
        j += 1;
    }
    None
}

/// Past a block comment's end from `from`, `depth` deep (nesting ones count their own opens); else the depth at
/// the line's end.
fn block_end(u: &[u16], from: usize, open: &str, close: &str, nest: bool, depth: u32) -> Result<usize, u32> {
    let mut j = from;
    let mut d = depth.max(1);
    while j < u.len() {
        if nest && starts(u, j, open) {
            d += 1;
            j += open.len();
            continue;
        }
        if starts(u, j, close) {
            d -= 1;
            j += close.len();
            if d == 0 {
                return Ok(j);
            }
            continue;
        }
        j += 1;
    }
    Err(d)
}

/// Past a Rust raw string's end (a quote and `hashes` #s).
fn raw_end(u: &[u16], from: usize, hashes: u32) -> Option<usize> {
    let mut j = from;
    while j < u.len() {
        if at(u, j, b'"') && (0..hashes as usize).all(|k| at(u, j + 1 + k, b'#')) {
            return Some(j + 1 + hashes as usize);
        }
        j += 1;
    }
    None
}

/// Past generic arguments (`<T, 'a>`, Rust's `::<T>`) from `i`, to what follows them; else `i`.
fn call_after_generics(u: &[u16], mut i: usize) -> usize {
    let from = i;
    if at(u, i, b':') && at(u, i + 1, b':') && at(u, i + 2, b'<') {
        i += 2;
    }
    if !at(u, i, b'<') {
        return from;
    }
    let mut depth = 0;
    for j in i..u.len().min(i + 120) {
        let c = u[j];
        if c == b'<' as u16 {
            depth += 1;
        } else if c == b'>' as u16 {
            depth -= 1;
            if depth == 0 {
                return skip_ws(u, j + 1);
            }
        } else if !(word_char(c) || ws(c) || b",'&:[];*.".iter().any(|&x| c == x as u16)) {
            return from;
        }
    }
    from
}

fn word_eq(w: &[u16], s: &str, fold: bool) -> bool {
    w.len() == s.len() && w.iter().zip(s.bytes()).all(|(&a, b)| if fold { a < 128 && (a as u8).eq_ignore_ascii_case(&b) } else { a == b as u16 })
}

fn listed(list: &[&str], w: &[u16], fold: bool) -> bool {
    list.iter().any(|s| word_eq(w, s, fold))
}

/// SCREAMING_CASE (two letters at least, no lower case): a constant.
fn screaming(w: &[u16]) -> bool {
    w.iter().filter(|&&c| alpha(c)).count() >= 2 && !w.iter().any(|&c| (b'a' as u16..=b'z' as u16).contains(&c))
}

// --- The lexer ----------------------------------------------------------------------------------------

/// One line of code. `issues` gets strings left open where the language doesn't let them run on.
pub fn lex(s: &Spec, u: &[u16], st: State, out: &mut Vec<Span>, issues: Option<&mut Vec<(usize, &'static str)>>) -> State {
    lex_to(s, u, st, out, issues).0
}

/// `lex`, and where PHP's code stopped before the line did: past its `?>`.
fn lex_to(s: &Spec, u: &[u16], st: State, out: &mut Vec<Span>, mut issues: Option<&mut Vec<(usize, &'static str)>>) -> (State, Option<usize>) {
    let n = u.len();
    let mut i = 0;
    match st & 0xF {
        K_COMMENT => {
            let (o, c) = s.block.unwrap_or(("/*", "*/"));
            match block_end(u, 0, o, c, s.nest, st >> 8) {
                Ok(e) => {
                    push(out, 0, e, Tok::Comment);
                    i = e;
                }
                Err(d) => {
                    push(out, 0, n, Tok::Comment);
                    return (K_COMMENT | (d << 8), None);
                }
            }
        }
        K_STR => {
            let Some(qt) = s.quotes.get(((st >> 4) & 0xF) as usize) else { return (0, None) };
            match close_of(u, 0, qt) {
                Some(e) => {
                    push(out, 0, e, Tok::Str);
                    i = e;
                }
                None => {
                    push(out, 0, n, Tok::Str);
                    return (st, None);
                }
            }
        }
        K_CPP_RAW => match cpp_raw_end(u, 0, (st >> 8) as usize) {
            Some(e) => {
                push(out, 0, e, Tok::Str);
                i = e;
            }
            None => {
                push(out, 0, n, Tok::Str);
                return (st, None);
            }
        },
        K_RAW => match raw_end(u, 0, st >> 8) {
            Some(e) => {
                push(out, 0, e, Tok::Str);
                i = e;
            }
            None => {
                push(out, 0, n, Tok::Str);
                return (st, None);
            }
        },
        K_SKIP => {
            let mut depth = st >> 8;
            let k = skip_ws(u, 0);
            let w0 = skip_ws(u, k + 1).min(n);
            let word = &u[w0..w0 + u[w0..].iter().take_while(|&&c| alpha(c)).count()];
            let mut over = false;
            if at(u, k, b'#') {
                if word.starts_with(&[b'i' as u16, b'f' as u16]) {
                    depth += 1;
                } else if word_eq(word, "endif", false) {
                    depth = depth.saturating_sub(1);
                    over = depth == 0;
                } else if word.starts_with(&[b'e' as u16, b'l' as u16]) {
                    over = depth == 1;
                }
            }
            if !over {
                push(out, 0, n, Tok::Comment);
                return (K_SKIP | (depth << 8), None);
            }
        }
        K_CS_RAW => match cs_raw_end(u, 0, (st >> 8) as usize) {
            Some(e) => {
                push(out, 0, e, Tok::Str);
                i = e;
            }
            None => {
                push(out, 0, n, Tok::Str);
                return (st, None);
            }
        },
        K_TPL_COMMENT => match (0..n).find(|&j| starts(u, j, "*/")) {
            Some(e) => {
                push(out, 0, e + 2, Tok::Comment);
                i = e + 2;
            }
            None => {
                push(out, 0, n, Tok::Comment);
                return (st, None);
            }
        },
        K_LUA => {
            let tok = if st & 0x10 != 0 { Tok::Comment } else { Tok::Str };
            match lua_close(u, 0, (st >> 8) as usize) {
                Some(e) => {
                    push(out, 0, e, tok);
                    i = e;
                }
                None => {
                    push(out, 0, n, tok);
                    return (st, None);
                }
            }
        }
        K_HEREDOC => match heredoc_end(s, u, st) {
            Some((a, e)) => {
                push(out, a, e, Tok::Tag);
                i = e;
            }
            None => {
                push(out, 0, n, Tok::Str);
                return (st, None);
            }
        },
        K_RB_DOC => {
            push(out, 0, n, Tok::Comment);
            return (if starts(u, 0, "=end") { 0 } else { st }, None);
        }
        _ => {}
    }
    if s.ruby && st == 0 && starts(u, 0, "=begin") {
        push(out, 0, n, Tok::Comment);
        return (K_RB_DOC, None);
    }
    // JavaScript's template strings: in one's text, and the ${...} open around here (their brace depths).
    let (mut in_text, mut tpl): (bool, Vec<u8>) = if matches!(st & 0xF, K_TPL | K_TPL_COMMENT) {
        let k = ((st >> 5) & 7) as usize;
        (st & 0x10 != 0, (0..k).map(|j| ((st >> (8 + 4 * j)) & 0xF) as u8).collect())
    } else {
        (false, Vec::new())
    };
    // A preprocessor directive: its word, and an #include's <file>.
    if s.preproc && i == 0 {
        let k = skip_ws(u, 0);
        if at(u, k, b'#') {
            let w0 = skip_ws(u, k + 1);
            let mut e = w0;
            while e < n && alpha(u[e]) {
                e += 1;
            }
            push(out, k, e, Tok::Tag);
            i = e;
            if word_eq(&u[w0..e], "include", false) || word_eq(&u[w0..e], "import", false) {
                let a = skip_ws(u, e);
                if at(u, a, b'<') {
                    if let Some(c) = (a..n).find(|&j| at(u, j, b'>')) {
                        push(out, a, c + 1, Tok::Str);
                        i = c + 1;
                    }
                }
            } else if listed(&["error", "warning", "region", "endregion"], &u[w0..e], false) || (word_eq(&u[w0..e], "pragma", false) && starts(u, skip_ws(u, e), "region")) {
                // Words to the line's end, not code: an apostrophe opens nothing.
                push(out, skip_ws(u, e), n, Tok::Str);
                return (0, None);
            } else if word_eq(&u[w0..e], "if", false) && never(u, e) {
                push(out, skip_ws(u, e), n, Tok::Comment);
                return (K_SKIP | (1 << 8), None);
            }
        }
    }
    // The last token was a value (a / after it divides; else it starts a regex).
    let mut operand = false;
    // JavaScript's open ( on this line: whether each is an if's or a loop's (a / after its ) starts a regex).
    let mut parens: Vec<bool> = Vec::new();
    // The heredoc whose lines follow this one.
    let mut doc = None;
    while i < n {
        if in_text {
            // A template's text: to its closing ` or a ${.
            let s0 = i;
            let mut j = i;
            loop {
                if j >= n {
                    push(out, s0, n, Tok::Str);
                    i = n;
                    break;
                }
                if u[j] == b'\\' as u16 {
                    j += 2;
                    continue;
                }
                if u[j] == b'`' as u16 {
                    push(out, s0, j + 1, Tok::Str);
                    i = j + 1;
                    in_text = false;
                    operand = true;
                    break;
                }
                if starts(u, j, "${") {
                    push(out, s0, j, Tok::Str);
                    push(out, j, j + 2, Tok::Tag);
                    tpl.push(0);
                    in_text = false;
                    i = j + 2;
                    operand = false;
                    break;
                }
                j += 1;
            }
            continue;
        }
        let c = u[i];
        if ws(c) {
            i += 1;
            continue;
        }
        if s.js {
            if c == b'`' as u16 {
                push(out, i, i + 1, Tok::Str);
                in_text = true;
                i += 1;
                continue;
            }
            if let Some(d) = tpl.last_mut() {
                if c == b'{' as u16 {
                    *d = d.saturating_add(1);
                } else if c == b'}' as u16 {
                    if *d == 0 {
                        // The ${...} ends: back to its template's text.
                        tpl.pop();
                        push(out, i, i + 1, Tok::Tag);
                        in_text = true;
                        i += 1;
                        continue;
                    }
                    *d -= 1;
                }
            }
        }
        if s.php && starts(u, i, "?>") {
            push(out, i, i + 2, Tok::Tag);
            return (0, Some(i + 2));
        }
        if s.bare_esc.is_some_and(|e| c == e as u16) {
            i += 2;
            operand = true;
            continue;
        }
        if s.lua {
            let comment = starts(u, i, "--");
            if let Some((from, eq)) = lua_open(u, if comment { i + 2 } else { i }) {
                let tok = if comment { Tok::Comment } else { Tok::Str };
                match lua_close(u, from, eq) {
                    Some(e) => {
                        push(out, i, e, tok);
                        i = e;
                        continue;
                    }
                    None => {
                        push(out, i, n, tok);
                        return (K_LUA | ((comment as State) << 4) | ((eq as State) << 8), None);
                    }
                }
            }
        }
        if s.cs {
            let d = u[i..].iter().take_while(|&&c| c == b'$' as u16).count();
            let quotes = u[i + d..].iter().take_while(|&&c| c == b'"' as u16).count();
            if quotes >= 3 {
                match cs_raw_end(u, i + d + quotes, quotes) {
                    Some(e) => {
                        push(out, i, e, Tok::Str);
                        i = e;
                        operand = true;
                        continue;
                    }
                    None => {
                        push(out, i, n, Tok::Str);
                        return (K_CS_RAW | ((quotes as State) << 8), None);
                    }
                }
            }
        }
        if (s.shell || s.ruby || s.php) && starts(u, i, "<<") {
            let skip = match heredoc(s, u, i) {
                Some((e, st)) if doc.is_none() => {
                    push(out, i, e, Tok::Tag);
                    doc = Some(st);
                    e
                }
                _ if at(u, i + 2, b'<') => i + 3,
                _ => i + 2,
            };
            i = skip;
            operand = false;
            continue;
        }
        if let Some((o, cl)) = s.block {
            if starts(u, i, o) {
                match block_end(u, i + o.len(), o, cl, s.nest, 1) {
                    Ok(e) => {
                        push(out, i, e, Tok::Comment);
                        i = e;
                        continue;
                    }
                    Err(d) => {
                        push(out, i, n, Tok::Comment);
                        if !tpl.is_empty() {
                            return ((tpl_state(false, &tpl) & !0xF) | K_TPL_COMMENT, None);
                        }
                        return (K_COMMENT | (d << 8), None);
                    }
                }
            }
        }
        if s.line.iter().any(|l| starts(u, i, l)) && !(s.hash_space && c == b'#' as u16 && i > 0 && !ws(u[i - 1]) && !at(u, i - 1, b';')) {
            // PHP's code ends in the middle of a comment too.
            if let Some(e) = (i..n).find(|&j| s.php && starts(u, j, "?>")) {
                push(out, i, e, Tok::Comment);
                i = e;
                continue;
            }
            push(out, i, n, Tok::Comment);
            break;
        }
        if s.rust {
            // Raw strings: r"..", r#".."#, br#".."#, cr#".."#.
            let p = if at(u, i, b'r') { i + 1 } else if (at(u, i, b'b') || at(u, i, b'c')) && at(u, i + 1, b'r') { i + 2 } else { usize::MAX };
            if p != usize::MAX && (i == 0 || !word_char(u[i - 1])) {
                let mut h = p;
                while at(u, h, b'#') {
                    h += 1;
                }
                if at(u, h, b'"') {
                    let hashes = (h - p) as State;
                    match raw_end(u, h + 1, hashes) {
                        Some(e) => {
                            push(out, i, e, Tok::Str);
                            i = e;
                            operand = true;
                            continue;
                        }
                        None => {
                            push(out, i, n, Tok::Str);
                            return (K_RAW | (hashes << 8), None);
                        }
                    }
                }
            }
            // A char ('a', '\n', '\u{1F600}') or a lifetime ('a, 'static).
            if c == b'\'' as u16 {
                if at(u, i + 1, b'\\') {
                    let e = (i + 3..n).find(|&j| at(u, j, b'\'')).map_or(n, |j| j + 1);
                    push(out, i, e, Tok::Str);
                    i = e;
                } else {
                    let after = if i + 1 < n && (0xD800..0xDC00).contains(&u[i + 1]) { i + 3 } else { i + 2 };
                    if at(u, after, b'\'') {
                        push(out, i, after + 1, Tok::Str);
                        i = after + 1;
                    } else if i + 1 < n && word_char(u[i + 1]) {
                        let mut e = i + 1;
                        while e < n && word_char(u[e]) {
                            e += 1;
                        }
                        push(out, i, e, Tok::Tag);
                        i = e;
                    } else {
                        i += 1;
                    }
                }
                operand = true;
                continue;
            }
            // #[attributes] and #![inner ones]: the # and the attribute's path; what's in it is lexed as code (it
            // can run over lines, and its brackets pair up).
            if c == b'#' as u16 && (at(u, i + 1, b'[') || (at(u, i + 1, b'!') && at(u, i + 2, b'['))) {
                let b = if at(u, i + 1, b'!') { i + 2 } else { i + 1 };
                push(out, i, b, Tok::Tag);
                push(out, b, b + 1, Tok::Punct);
                let w = skip_ws(u, b + 1);
                let mut e = w;
                while e < n && (word_char(u[e]) || (at(u, e, b':') && at(u, e + 1, b':')) || (e > w && at(u, e - 1, b':') && at(u, e, b':'))) {
                    e += 1;
                }
                push(out, w, e, Tok::Tag);
                i = e;
                operand = false;
                continue;
            }
        }
        if let Some(k) = s.quotes.iter().position(|qt| starts(u, i, qt.open)) {
            match string(s, u, i, i, k, out, issues.as_deref_mut()) {
                Ok(e) => {
                    i = e;
                    operand = true;
                    continue;
                }
                Err(st) => return (st, None),
            }
        }
        // SQL's [names], which can hold anything.
        if s.sql && c == b'[' as u16 && (i == 0 || !(word_char(u[i - 1]) || at(u, i - 1, b']') || at(u, i - 1, b')'))) && u.get(i + 1).is_some_and(|&c| alpha(c) || c == b'_' as u16) {
            if let Some(e) = (i + 1..n).find(|&j| at(u, j, b']')) {
                push(out, i, i + 1, Tok::Punct);
                push(out, e, e + 1, Tok::Punct);
                i = e + 1;
                continue;
            }
        }
        // JSX's <tags>, where a value is expected.
        if s.js && c == b'<' as u16 && !operand {
            let a = if at(u, i + 1, b'/') { i + 2 } else { i + 1 };
            if u.get(a).is_some_and(|&c| alpha(c) || c == b'>' as u16) {
                let e = a + u[a..].iter().take_while(|&&c| word_char(c) || c == b'.' as u16).count();
                push(out, i, if e == a { a + 1 } else { e }, Tok::Tag);
                i = if e == a { a + 1 } else { e };
                operand = true;
                continue;
            }
        }
        // After a name in Ruby, `puts /x/` is a regex and `a / b` divides.
        let argument = s.ruby && operand && i > 0 && ws(u[i - 1]) && u.get(i + 1).is_some_and(|&c| !ws(c) && c != b'=' as u16) && after_name(u, i);
        // Ruby's %w(a b), %r{x}, %(text).
        if s.ruby && c == b'%' as u16 && (!operand || argument) {
            let kind = u.get(i + 1).is_some_and(|&c| b"rwWqQiIsx".iter().any(|&x| c == x as u16));
            let o = i + 1 + kind as usize;
            if let Some(&open) = u.get(o).filter(|&&c| c < 128 && !word_char(c) && !ws(c) && (kind || b"([{<|!".contains(&(c as u8)))) {
                let close = BRACKET_PAIRS.iter().find(|b| b.0 as u16 == open).map_or(open, |b| b.1 as u16);
                let (mut j, mut depth) = (o + 1, 1);
                while j < n && depth > 0 {
                    if u[j] == b'\\' as u16 {
                        j += 1;
                    } else if u[j] == close {
                        depth -= 1;
                    } else if u[j] == open {
                        depth += 1;
                    }
                    j += 1;
                }
                push(out, i, j.min(n), Tok::Str);
                i = j;
                operand = true;
                continue;
            }
        }
        // A regex literal where a value is expected.
        if (s.js || s.ruby) && c == b'/' as u16 && (!operand || argument) {
            let mut j = i + 1;
            let mut class = false;
            let mut end = None;
            while j < n {
                let d = u[j];
                if d == b'\\' as u16 {
                    j += 2;
                    continue;
                }
                if d == b'[' as u16 {
                    class = true;
                } else if d == b']' as u16 {
                    class = false;
                } else if d == b'/' as u16 && !class {
                    end = Some(j + 1);
                    break;
                }
                j += 1;
            }
            if let Some(mut e) = end.filter(|&e| e > i + 2) {
                while e < n && alpha(u[e]) {
                    e += 1;
                }
                push(out, i, e, Tok::Lit);
                i = e;
                operand = true;
                continue;
            }
        }
        if s.dollar && c == b'$' as u16 {
            let s0 = i;
            if at(u, i + 1, b'{') {
                let e = (i + 2..n).find(|&j| at(u, j, b'}')).map_or(n, |j| j + 1);
                push(out, s0, e, Tok::Key);
                i = e;
            } else if i + 1 < n && word_char(u[i + 1]) {
                let mut e = i + 1;
                while e < n && (word_char(u[e]) || (s.ps && at(u, e, b':') && e + 1 < n && word_char(u[e + 1]) && e > i + 1)) {
                    e += 1;
                }
                let name = &u[i + 1..e];
                push(out, s0, e, if s.ps && listed(s.lits, name, true) { Tok::Lit } else { Tok::Key });
                i = e;
            } else if i + 1 < n && b"?#@*!$_0123456789-".iter().any(|&x| u[i + 1] == x as u16) {
                push(out, s0, i + 2, Tok::Key);
                i += 2;
            } else {
                i += 1;
            }
            operand = true;
            continue;
        }
        if s.at && c == b'@' as u16 && i + 1 < n && (alpha(u[i + 1]) || at(u, i + 1, b'_')) {
            let mut e = i + 1;
            while e < n && (word_char(u[e]) || (at(u, e, b'.') && e + 1 < n && alpha(u[e + 1]))) {
                e += 1;
            }
            push(out, i, e, Tok::Tag);
            i = e;
            continue;
        }
        if s.ps {
            // -operators and -Parameters.
            if c == b'-' as u16 && i + 1 < n && alpha(u[i + 1]) && (i == 0 || !word_char(u[i - 1])) {
                let mut e = i + 1;
                while e < n && (word_char(u[e]) || at(u, e, b'-')) {
                    e += 1;
                }
                push(out, i, e, if listed(s.keywords, &u[i..e], true) { Tok::Keyword } else { Tok::Attr });
                i = e;
                operand = false;
                continue;
            }
            // [type]
            if c == b'[' as u16 {
                if let Some(e) = (i + 1..n).find(|&j| at(u, j, b']')) {
                    if e > i + 1 && u[i + 1..e].iter().all(|&d| word_char(d) || d == b'.' as u16) && alpha(u[i + 1]) {
                        push(out, i, i + 1, Tok::Punct);
                        push(out, i + 1, e, Tok::Type);
                        push(out, e, e + 1, Tok::Punct);
                        i = e + 1;
                        continue;
                    }
                }
            }
        }
        // A number (not inside a name: x86, utf8).
        if (digit(c) || (c == b'.' as u16 && i + 1 < n && digit(u[i + 1]))) && (i == 0 || !word_char(u[i - 1])) {
            let s0 = i;
            let hex = at(u, i, b'0') && i + 1 < n && (u[i + 1] | 0x20) == b'x' as u16;
            i += 1;
            while i < n {
                let d = u[i];
                let exp = !hex && i > s0 && (u[i - 1] | 0x20) == b'e' as u16;
                if word_char(d) || (d == b'.' as u16 && i + 1 < n && digit(u[i + 1])) || ((d == b'+' as u16 || d == b'-' as u16) && exp) || (s.c && d == b'\'' as u16 && i + 1 < n && (digit(u[i + 1]) || (hex && alpha(u[i + 1])))) {
                    i += 1;
                } else {
                    break;
                }
            }
            push(out, s0, i, Tok::Num);
            operand = true;
            continue;
        }
        // A name: a keyword, literal or type, a call, a macro.
        if alpha(c) || c == b'_' as u16 || c > 127 || (s.js && c == b'$' as u16) {
            let s0 = i;
            while i < n && (word_char(u[i]) || (s.js && at(u, i, b'$')) || (s.dash && at(u, i, b'-') && i + 1 < n && word_char(u[i + 1]))) {
                i += 1;
            }
            let w = &u[s0..i];
            // C++'s raw strings: R"( ... )", R"x( ... )x", with L, u, U or u8 before.
            if s.c && at(u, i, b'"') && w.last() == Some(&(b'R' as u16)) && w.len() <= 3 {
                if let Some(p) = (i + 1..n.min(i + 18)).find(|&j| at(u, j, b'(')) {
                    let delim = p - i - 1;
                    match cpp_raw_end(u, p + 1, delim) {
                        Some(e) => {
                            push(out, s0, e, Tok::Str);
                            i = e;
                            operand = true;
                            continue;
                        }
                        None => {
                            push(out, s0, n, Tok::Str);
                            return (K_CPP_RAW | ((delim as State) << 8), None);
                        }
                    }
                }
            }
            // A string's prefix: Python's f"..", Rust's b"..".
            if !s.prefixes.is_empty() && w.len() <= 2 && w.iter().all(|&d| d < 128 && s.prefixes.contains(d as u8 as char)) {
                if let Some(k) = s.quotes.iter().position(|qt| starts(u, i, qt.open)) {
                    match string(s, u, s0, i, k, out, issues.as_deref_mut()) {
                        Ok(e) => {
                            i = e;
                            operand = true;
                            continue;
                        }
                        Err(st) => return (st, None),
                    }
                }
            }
            let next = skip_ws(u, i);
            let tok = if listed(s.keywords, w, s.fold) {
                Some(Tok::Keyword)
            } else if listed(s.lits, w, s.fold) {
                Some(Tok::Lit)
            } else if listed(s.types, w, s.fold) || (s.c && w.len() > 2 && w.ends_with(&[b'_' as u16, b't' as u16])) {
                Some(Tok::Type)
            } else if s.rust && at(u, i, b'!') && !at(u, i + 1, b'=') {
                Some(Tok::Func)
            } else if at(u, call_after_generics(u, next), b'(') || (s.ps && w.contains(&(b'-' as u16))) {
                Some(Tok::Func)
            } else if !s.fold && screaming(w) {
                Some(Tok::Lit)
            } else if s.upper_types && (b'A' as u16..=b'Z' as u16).contains(&w[0]) {
                Some(Tok::Type)
            } else {
                None
            };
            if let Some(t) = tok {
                push(out, s0, i, t);
            }
            operand = tok != Some(Tok::Keyword) || listed(&["this", "self", "super"], w, false);
            continue;
        }
        if c < 128 && b"()[]{}".contains(&(c as u8)) {
            if s.js && c == b'(' as u16 {
                parens.push(out.last().is_some_and(|k| k.tok == Tok::Keyword && skip_ws(u, k.b) == i && listed(&["if", "while", "for", "with"], &u[k.a..k.b], false)));
            }
            push(out, i, i + 1, Tok::Punct);
            operand = (c == b')' as u16 && !(s.js && parens.pop().unwrap_or(false))) || c == b']' as u16 || c == b'}' as u16;
            i += 1;
            continue;
        }
        operand = false;
        i += 1;
    }
    if in_text || !tpl.is_empty() {
        return (tpl_state(in_text, &tpl), None);
    }
    (doc.unwrap_or(0), None)
}

/// The brackets Ruby's %() can use.
const BRACKET_PAIRS: [(u8, u8); 4] = [(b'(', b')'), (b'[', b']'), (b'{', b'}'), (b'<', b'>')];

// --- PHP ----------------------------------------------------------------------------------------------

/// In PHP's code, whose state is the low bits; else in the page around it, whose own (`syntax::xml`) is from bit 27.
const P_CODE: State = 1 << 31;

/// The state PHP code without its <?php starts in (a Markdown fence).
pub const PHP_CODE: State = P_CODE;

/// PHP: HTML, with code from <?php or <?= to ?>.
pub fn php(u: &[u16], st: State, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut i = 0;
    let mut html = (st >> 27) & 0xF;
    let mut code = (st & P_CODE != 0).then_some(st & 0x7FF_FFFF);
    loop {
        let base = out.len();
        let mut done = None;
        if let Some(c) = code {
            let (next, end) = lex_to(&PHP, &u[i..], c, out, None);
            match end {
                Some(e) => {
                    out[base..].iter_mut().for_each(|s| (s.a, s.b) = (s.a + i, s.b + i));
                    i += e;
                    code = None;
                    continue;
                }
                None => done = Some(P_CODE | (html << 27) | (next & 0x7FF_FFFF)),
            }
        } else {
            let open = (i..n).find(|&j| starts(u, j, "<?") && (at(u, j + 2, b'=') || starts_fold(u, j + 2, "php") || j + 2 == n || ws(u[j + 2])));
            html = crate::syntax::html(&u[i..open.unwrap_or(n)], html, out);
            match open {
                Some(o) => {
                    out[base..].iter_mut().for_each(|s| (s.a, s.b) = (s.a + i, s.b + i));
                    let e = if at(u, o + 2, b'=') { o + 3 } else if starts_fold(u, o + 2, "php") { o + 5 } else { o + 2 };
                    push(out, o, e, Tok::Tag);
                    i = e;
                    code = Some(0);
                    continue;
                }
                None => done = Some(html << 27).or(done),
            }
        }
        out[base..].iter_mut().for_each(|s| (s.a, s.b) = (s.a + i, s.b + i));
        if let Some(st) = done {
            return st;
        }
    }
}


/// A string from `start` (its prefix, if any) whose quote `k` opens at `i`: Ok(past it), or the state to leave
/// when it runs on past the line.
fn string(s: &Spec, u: &[u16], start: usize, i: usize, k: usize, out: &mut Vec<Span>, issues: Option<&mut Vec<(usize, &'static str)>>) -> Result<usize, State> {
    let qt = &s.quotes[k];
    let n = u.len();
    match close_of(u, i + qt.open.len(), qt) {
        Some(e) => {
            push(out, start, e, Tok::Str);
            Ok(e)
        }
        None => {
            push(out, start, n, Tok::Str);
            if qt.multi {
                return Err(K_STR | ((k as State) << 4));
            }
            // A backslash at the end carries it on to the next line (C, Python).
            if qt.esc.is_some_and(|e| u.last() == Some(&(e as u16))) {
                return Err(K_STR | ((k as State) << 4));
            }
            if let Some(v) = issues {
                v.push((start, "This string is never closed"));
            }
            Ok(n)
        }
    }
}

// --- Batch --------------------------------------------------------------------------------------------

const BATCH_KEYWORDS: &[&str] = &[
    "echo", "set", "if", "else", "for", "in", "do", "goto", "call", "exit", "not", "exist", "defined", "errorlevel", "setlocal", "endlocal", "shift", "pause", "cd", "pushd", "popd", "start", "title",
    "cls", "copy", "del", "move", "ren", "md", "mkdir", "rd", "rmdir", "type", "choice", "equ", "neq", "lss", "leq", "gtr", "geq", "off", "on", "enabledelayedexpansion", "enableextensions",
];

pub fn batch(u: &[u16], out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut i = skip_ws(u, 0);
    if at(u, i, b'@') {
        push(out, i, i + 1, Tok::Punct);
        i += 1;
    }
    if starts(u, i, "::") || (starts_fold(u, i, "rem") && (i + 3 == n || ws(u[i + 3]))) {
        push(out, i, n, Tok::Comment);
        return 0;
    }
    if at(u, i, b':') {
        push(out, i, n, Tok::Tag);
        return 0;
    }
    while i < n {
        let c = u[i];
        if c == b'"' as u16 {
            let e = (i + 1..n).find(|&j| at(u, j, b'"')).map_or(n, |j| j + 1);
            push(out, i, e, Tok::Str);
            i = e;
        } else if c == b'%' as u16 {
            // %var%, %~dp0, %%i, %1.
            let e = if at(u, i + 1, b'%') {
                let mut e = i + 2;
                while e < n && word_char(u[e]) {
                    e += 1;
                }
                e
            } else if i + 1 < n && (digit(u[i + 1]) || at(u, i + 1, b'~') || at(u, i + 1, b'*')) {
                let mut e = i + 2;
                while e < n && (alpha(u[e]) || digit(u[e])) && !digit(u[e - 1]) {
                    e += 1;
                }
                e
            } else {
                (i + 1..n).find(|&j| at(u, j, b'%')).map_or(i + 1, |j| j + 1)
            };
            push(out, i, e, Tok::Key);
            i = e;
        } else if c == b'!' as u16 && (i + 1..n).find(|&j| at(u, j, b'!')).is_some_and(|j| j > i + 1 && u[i + 1..j].iter().all(|&d| word_char(d))) {
            let e = (i + 1..n).find(|&j| at(u, j, b'!')).unwrap() + 1;
            push(out, i, e, Tok::Key);
            i = e;
        } else if alpha(c) {
            let s0 = i;
            while i < n && (word_char(u[i]) || at(u, i, b'.')) {
                i += 1;
            }
            if listed(BATCH_KEYWORDS, &u[s0..i], true) {
                push(out, s0, i, Tok::Keyword);
            }
        } else if digit(c) && (i == 0 || !word_char(u[i - 1])) {
            let s0 = i;
            while i < n && digit(u[i]) {
                i += 1;
            }
            push(out, s0, i, Tok::Num);
        } else if c == b'(' as u16 || c == b')' as u16 {
            push(out, i, i + 1, Tok::Punct);
            i += 1;
        } else {
            i += 1;
        }
    }
    0
}

// --- CSS ----------------------------------------------------------------------------------------------

const CSS_COMMENT: State = 1;
/// In a property's value, which runs on to the next line.
const CSS_VALUE: State = 2;

/// Whether a { comes before the next ; from `from` (a rule, not a value). SCSS's #{...} isn't one.
fn css_rule(u: &[u16], from: usize) -> bool {
    (from..u.len()).take_while(|&j| !at(u, j, b';')).any(|j| at(u, j, b'{') && !(j > 0 && at(u, j - 1, b'#')))
}

/// CSS (and SCSS/LESS, `line_comments`): selectors, at-rules, properties and their values. The state keeps the
/// brace depth (bits 8 up), whether a comment is open and whether a value is.
pub fn css(u: &[u16], st: State, line_comments: bool, out: &mut Vec<Span>) -> State {
    let n = u.len();
    let mut depth = st >> 8;
    let mut i = 0;
    if st & CSS_COMMENT != 0 {
        match (0..n).find(|&j| starts(u, j, "*/")) {
            Some(e) => {
                push(out, 0, e + 2, Tok::Comment);
                i = e + 2;
            }
            None => {
                push(out, 0, n, Tok::Comment);
                return st;
            }
        }
    }
    // After a property's colon, until ; or }.
    let mut value = st & CSS_VALUE != 0 && !css_rule(u, i);
    // url(...) without quotes, which can hold anything (//, ;).
    let url = |i: usize| starts_fold(u, i, "url(") && (i == 0 || !(word_char(u[i - 1]) || at(u, i - 1, b'-'))) && !matches!(u.get(skip_ws(u, i + 4)).map(|&c| c as u8), Some(b'"' | b'\'') | None);
    while i < n {
        let c = u[i];
        if ws(c) {
            i += 1;
        } else if starts(u, i, "/*") {
            match (i + 2..n).find(|&j| starts(u, j, "*/")) {
                Some(e) => {
                    push(out, i, e + 2, Tok::Comment);
                    i = e + 2;
                }
                None => {
                    push(out, i, n, Tok::Comment);
                    return CSS_COMMENT | if value { CSS_VALUE } else { 0 } | (depth << 8);
                }
            }
        } else if line_comments && starts(u, i, "//") {
            push(out, i, n, Tok::Comment);
            break;
        } else if url(i) {
            push(out, i, i + 3, Tok::Func);
            push(out, i + 3, i + 4, Tok::Punct);
            let e = (i + 4..n).find(|&j| at(u, j, b')')).unwrap_or(n);
            push(out, i + 4, e, Tok::Str);
            push(out, e, (e + 1).min(n), Tok::Punct);
            i = e + 1;
        } else if line_comments && starts(u, i, "#{") && (i + 2..n).any(|j| at(u, j, b'}')) {
            let e = (i + 2..n).find(|&j| at(u, j, b'}')).map_or(n, |j| j + 1);
            push(out, i, e, Tok::Key);
            i = e;
        } else if c == b'"' as u16 || c == b'\'' as u16 {
            let mut e = i + 1;
            while e < n && u[e] != c {
                e += if at(u, e, b'\\') { 2 } else { 1 };
            }
            let e = (e + 1).min(n);
            push(out, i, e, Tok::Str);
            i = e;
        } else if c == b'{' as u16 {
            push(out, i, i + 1, Tok::Punct);
            depth += 1;
            value = false;
            i += 1;
        } else if c == b'}' as u16 {
            push(out, i, i + 1, Tok::Punct);
            depth = depth.saturating_sub(1);
            value = false;
            i += 1;
        } else if c == b'(' as u16 || c == b')' as u16 || c == b'[' as u16 || c == b']' as u16 {
            push(out, i, i + 1, Tok::Punct);
            i += 1;
        } else if c == b';' as u16 {
            value = false;
            i += 1;
        } else if c == b'@' as u16 && i + 1 < n && alpha(u[i + 1]) {
            let mut e = i + 1;
            while e < n && (word_char(u[e]) || at(u, e, b'-')) {
                e += 1;
            }
            push(out, i, e, Tok::Keyword);
            i = e;
        } else if value {
            if c == b'!' as u16 {
                let mut e = i + 1;
                while e < n && alpha(u[e]) {
                    e += 1;
                }
                push(out, i, e, Tok::Keyword);
                i = e;
            } else if c == b'#' as u16 {
                let mut e = i + 1;
                while e < n && word_char(u[e]) {
                    e += 1;
                }
                push(out, i, e, Tok::Num);
                i = e;
            } else if digit(c) || ((c == b'.' as u16 || c == b'-' as u16) && i + 1 < n && digit(u[i + 1])) {
                let mut e = i + 1;
                while e < n && (word_char(u[e]) || at(u, e, b'.') || at(u, e, b'%')) {
                    e += 1;
                }
                push(out, i, e, Tok::Num);
                i = e;
            } else if word_char(c) || c == b'-' as u16 || c == b'$' as u16 {
                let mut e = i + 1;
                while e < n && (word_char(u[e]) || at(u, e, b'-')) {
                    e += 1;
                }
                let tok = if at(u, e, b'(') {
                    Tok::Func
                } else if c == b'$' as u16 || starts(u, i, "--") {
                    Tok::Key
                } else {
                    Tok::Lit
                };
                push(out, i, e, tok);
                i = e;
            } else {
                i += 1;
            }
        } else {
            // A property (a name, then a colon, and no { before the ; on the line: else a nested selector).
            if word_char(c) || c == b'-' as u16 || c == b'$' as u16 {
                let mut e = i + 1;
                while e < n && (word_char(u[e]) || at(u, e, b'-')) {
                    e += 1;
                }
                let colon = skip_ws(u, e);
                if (depth > 0 || c == b'$' as u16) && at(u, colon, b':') && !css_rule(u, colon) {
                    push(out, i, e, Tok::Key);
                    push(out, colon, colon + 1, Tok::Punct);
                    i = colon + 1;
                    value = true;
                    continue;
                }
            }
            // A selector: up to its { or , (pseudo-classes and all).
            // Its brackets (`:not(.a)`, `@media (...)`) are punctuation, so they pair up.
            let tag = |out: &mut Vec<Span>, a: usize, b: usize| {
                let mut e = b;
                while e > a && ws(u[e - 1]) {
                    e -= 1;
                }
                let a = skip_ws(u, a).min(e);
                push(out, a, e, Tok::Tag);
            };
            let mut s0 = i;
            let from = i;
            while i < n && !b"{},;\"'".iter().any(|&x| u[i] == x as u16) && !starts(u, i, "/*") && !(line_comments && (starts(u, i, "//") || starts(u, i, "#{"))) && !url(i) {
                if b"()[]".iter().any(|&x| u[i] == x as u16) {
                    tag(out, s0, i);
                    push(out, i, i + 1, Tok::Punct);
                    s0 = i + 1;
                }
                i += 1;
            }
            tag(out, s0, i);
            if at(u, i, b',') || at(u, i, b';') || i == from {
                i += 1;
            }
        }
    }
    (if value { CSS_VALUE } else { 0 }) | (depth << 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(s: &Spec, lines: &[&str]) -> Vec<Vec<(String, Tok)>> {
        let mut st = 0;
        lines
            .iter()
            .map(|l| {
                let u: Vec<u16> = l.encode_utf16().collect();
                let mut out = Vec::new();
                st = lex(s, &u, st, &mut out, None);
                out.iter().map(|sp| (String::from_utf16_lossy(&u[sp.a..sp.b]), sp.tok)).collect()
            })
            .collect()
    }

    fn has(v: &[(String, Tok)], s: &str, t: Tok) -> bool {
        v.iter().any(|(x, k)| x == s && *k == t)
    }

    #[test]
    fn rust() {
        let v = spans(&RUST, &["#[derive(Debug)]", "pub fn main<'a>(x: &'a str) -> Option<u32> { // c", "    let c = '\\n'; let s = r#\"raw \"q\"\"#;", "    println!(\"{}\", MAX_LEN /* b", "    */ + 0x1F_u8);", "    let s = \"multi", "line\"; Self::new(1.5e3)"]);
        assert!(has(&v[0], "#", Tok::Tag));
        assert!(has(&v[0], "derive", Tok::Tag));
        assert!(has(&v[0], "Debug", Tok::Type));
        assert!(has(&v[1], "pub", Tok::Keyword));
        assert!(has(&v[1], "main", Tok::Func));
        assert!(has(&v[1], "'a", Tok::Tag));
        assert!(has(&v[1], "str", Tok::Type));
        assert!(has(&v[1], "Option", Tok::Type));
        assert!(has(&v[1], "u32", Tok::Type));
        assert!(has(&v[1], "// c", Tok::Comment));
        assert!(has(&v[1], "{", Tok::Punct));
        assert!(has(&v[2], "'\\n'", Tok::Str));
        assert!(has(&v[2], "r#\"raw \"q\"\"#", Tok::Str));
        assert!(has(&v[3], "println", Tok::Func));
        assert!(has(&v[3], "MAX_LEN", Tok::Lit));
        assert!(has(&v[3], "/* b", Tok::Comment));
        assert!(has(&v[4], "    */", Tok::Comment));
        assert!(has(&v[4], "0x1F_u8", Tok::Num));
        assert!(has(&v[5], "\"multi", Tok::Str));
        assert!(has(&v[6], "line\"", Tok::Str));
        assert!(has(&v[6], "Self", Tok::Lit));
        assert!(has(&v[6], "1.5e3", Tok::Num));
    }

    #[test]
    fn python() {
        let v = spans(&PYTHON, &["@dataclass", "def area(self, r: float) -> float:  # c", "    s = f'{r}' + rb\"x\"", "    \"\"\"doc", "    string\"\"\"", "    return None if r < 0 else 3.14 * r ** 2"]);
        assert!(has(&v[0], "@dataclass", Tok::Tag));
        assert!(has(&v[1], "def", Tok::Keyword));
        assert!(has(&v[1], "area", Tok::Func));
        assert!(has(&v[1], "self", Tok::Lit));
        assert!(has(&v[1], "float", Tok::Type));
        assert!(has(&v[1], "# c", Tok::Comment));
        assert!(has(&v[2], "f'{r}'", Tok::Str));
        assert!(has(&v[2], "rb\"x\"", Tok::Str));
        assert!(has(&v[3], "\"\"\"doc", Tok::Str));
        assert!(has(&v[4], "    string\"\"\"", Tok::Str));
        assert!(has(&v[5], "None", Tok::Lit));
        assert!(has(&v[5], "3.14", Tok::Num));
    }

    #[test]
    fn javascript() {
        let v = spans(&JAVASCRIPT, &["const re = /[a-z/]+/gi, half = n / 2;", "export default class App extends Base {", "  render() { return `hi ${name}", "  there` }"]);
        assert!(has(&v[0], "const", Tok::Keyword));
        assert!(has(&v[0], "/[a-z/]+/gi", Tok::Lit));
        assert!(has(&v[0], "2", Tok::Num));
        assert!(!v[0].iter().any(|(x, _)| x.starts_with("/ 2")));
        assert!(has(&v[1], "App", Tok::Type));
        assert!(has(&v[2], "render", Tok::Func));
        assert!(has(&v[2], "`", Tok::Str));
        assert!(has(&v[2], "hi ", Tok::Str));
        assert!(has(&v[2], "${", Tok::Tag));
        assert!(has(&v[2], "}", Tok::Tag));
        assert!(has(&v[3], "  there`", Tok::Str));
        // Templates inside a template's ${...}, over lines.
        let v = spans(&JAVASCRIPT, &["x = `<a>${ok ? `<b ${y}>` : ''}", "${f({", "  z: 1 })}</a>`; go();"]);
        assert!(has(&v[0], "<b ", Tok::Str));
        assert!(has(&v[0], "''", Tok::Str));
        assert!(has(&v[1], "f", Tok::Func));
        assert!(has(&v[2], "</a>`", Tok::Str));
        assert!(has(&v[2], "go", Tok::Func));
    }

    #[test]
    fn c_family() {
        let v = spans(&C, &["#include <stdio.h>", "static uint8_t buf[MAX]; int main(void) { printf(\"%d\\n\", 'x'); }"]);
        assert!(has(&v[0], "#include", Tok::Tag));
        assert!(has(&v[0], "<stdio.h>", Tok::Str));
        assert!(has(&v[1], "static", Tok::Keyword));
        assert!(has(&v[1], "uint8_t", Tok::Type));
        assert!(has(&v[1], "MAX", Tok::Lit));
        assert!(has(&v[1], "printf", Tok::Func));
        assert!(has(&v[1], "'x'", Tok::Str));
        let v = spans(&CSHARP, &["var p = @\"C:\\dir\"\"s\"; string s = $\"{x}\";"]);
        assert!(has(&v[0], "@\"C:\\dir\"\"s\"", Tok::Str));
        assert!(has(&v[0], "$\"{x}\"", Tok::Str));
        assert!(has(&v[0], "string", Tok::Type));
        let v = spans(&CPP, &["auto n = 1'000'000;", "auto s = R\"({\"id\":\")\" + id + u8R\"x(multi", "line )\" )x\"; auto w = L\"wide\";"]);
        assert!(has(&v[0], "1'000'000", Tok::Num));
        assert!(has(&v[1], "R\"({\"id\":\")\"", Tok::Str));
        assert!(has(&v[1], "u8R\"x(multi", Tok::Str));
        assert!(has(&v[2], "line )\" )x\"", Tok::Str));
        assert!(has(&v[2], "L\"wide\"", Tok::Str));
    }

    #[test]
    fn shells() {
        let v = spans(&SHELL, &["if [ -f \"$HOME/x\" ]; then echo ${PATH} $# # note", "  apt-get install foo"]);
        assert!(has(&v[0], "if", Tok::Keyword));
        assert!(has(&v[0], "\"$HOME/x\"", Tok::Str));
        assert!(has(&v[0], "${PATH}", Tok::Key));
        assert!(has(&v[0], "$#", Tok::Key));
        assert!(has(&v[0], "# note", Tok::Comment));
        let v = spans(&POWERSHELL, &["<# block", "#> Get-ChildItem -Path $env:TEMP | Where-Object { $_.Length -gt 1KB -and $true }", "[string]$s = 'it''s'"]);
        assert!(has(&v[0], "<# block", Tok::Comment));
        assert!(has(&v[1], "#>", Tok::Comment));
        assert!(has(&v[1], "Get-ChildItem", Tok::Func));
        assert!(has(&v[1], "-Path", Tok::Attr));
        assert!(has(&v[1], "$env:TEMP", Tok::Key));
        assert!(has(&v[1], "-gt", Tok::Keyword));
        assert!(has(&v[1], "$true", Tok::Lit));
        assert!(has(&v[2], "string", Tok::Type));
        assert!(has(&v[2], "'it''s'", Tok::Str));
        let u: Vec<u16> = "@echo off & set X=%~dp0 & echo %X% !Y! %%i".encode_utf16().collect();
        let mut out = Vec::new();
        batch(&u, &mut out);
        let got: Vec<(String, Tok)> = out.iter().map(|s| (String::from_utf16_lossy(&u[s.a..s.b]), s.tok)).collect();
        assert!(has(&got, "echo", Tok::Keyword));
        assert!(has(&got, "%~dp0", Tok::Key));
        assert!(has(&got, "%X%", Tok::Key));
        assert!(has(&got, "!Y!", Tok::Key));
        assert!(has(&got, "%%i", Tok::Key));
        let u: Vec<u16> = "rem a comment".encode_utf16().collect();
        out.clear();
        batch(&u, &mut out);
        assert_eq!(out[0].tok, Tok::Comment);
    }

    #[test]
    fn sql_and_css() {
        let v = spans(&SQL, &["SELECT name, COUNT(*) FROM users WHERE note = 'it''s' -- c"]);
        assert!(has(&v[0], "SELECT", Tok::Keyword));
        assert!(has(&v[0], "COUNT", Tok::Func));
        assert!(has(&v[0], "'it''s'", Tok::Str));
        assert!(has(&v[0], "-- c", Tok::Comment));
        let mut st = 0;
        let lines = ["@media (max-width: 600px) {", "  .card:hover > a, #id {", "    color: #fff !important; margin: 0 auto;", "    background: url(\"x.png\") rgb(1, 2, 3); /* c", "  */ } }"];
        let mut all = Vec::new();
        for l in lines {
            let u: Vec<u16> = l.encode_utf16().collect();
            let mut out = Vec::new();
            st = css(&u, st, false, &mut out);
            all.push(out.iter().map(|s| (String::from_utf16_lossy(&u[s.a..s.b]), s.tok)).collect::<Vec<_>>());
        }
        assert!(has(&all[0], "@media", Tok::Keyword));
        assert!(has(&all[1], ".card:hover > a", Tok::Tag));
        assert!(has(&all[1], "#id", Tok::Tag));
        assert!(has(&all[2], "color", Tok::Key));
        assert!(has(&all[2], "#fff", Tok::Num));
        assert!(has(&all[2], "!important", Tok::Keyword));
        assert!(has(&all[2], "auto", Tok::Lit));
        assert!(has(&all[3], "rgb", Tok::Func));
        assert!(has(&all[3], "\"x.png\"", Tok::Str));
        assert!(has(&all[4], "  */", Tok::Comment));
        assert_eq!(st, 0);
    }

    fn sheet(lines: &[&str]) -> Vec<Vec<(String, Tok)>> {
        let mut st = 0;
        lines
            .iter()
            .map(|l| {
                let u: Vec<u16> = l.encode_utf16().collect();
                let mut out = Vec::new();
                st = css(&u, st, true, &mut out);
                out.iter().map(|s| (String::from_utf16_lossy(&u[s.a..s.b]), s.tok)).collect()
            })
            .collect()
    }

    /// A url() without quotes holding // hung the lexer after an @import.
    #[test]
    fn css_urls_and_values_over_lines() {
        let v = sheet(&["@import url(http://x.com/css?family=Inter);", "a {", "  background:", "    url(//x.com/a.png) no-repeat;", "  color: red; // note", "}", ".b { width: calc(#{$w} + 1px); }", "li:hover,", "li:focus { top: 0 }"]);
        assert!(has(&v[0], "http://x.com/css?family=Inter", Tok::Str), "{:?}", v[0]);
        assert!(has(&v[3], "//x.com/a.png", Tok::Str) && has(&v[3], "no-repeat", Tok::Lit), "{:?}", v[3]);
        assert!(has(&v[4], "color", Tok::Key) && has(&v[4], "// note", Tok::Comment), "{:?}", v[4]);
        assert!(has(&v[6], ".b", Tok::Tag) && has(&v[6], "#{$w}", Tok::Key) && has(&v[6], "1px", Tok::Num), "{:?}", v[6]);
        assert!(has(&v[8], "li:focus", Tok::Tag) && has(&v[8], "top", Tok::Key), "{:?}", v[8]);
        // A nested list of selectors isn't a value either.
        let v = sheet(&["ul {", "  a:hover,", "  a:focus { top: 0 }", "}"]);
        assert!(has(&v[2], "a:focus", Tok::Tag), "{:?}", v[2]);
    }

    /// What ends a string or comment in each language, so the lines after it aren't coloured as one.
    #[test]
    fn what_follows_is_code() {
        let v = spans(&SHELL, &["echo 'it'\\''s'; ls", "cat <<EOF | grep 'x'", "Don't", "EOF", "exit 1", "y=$((1 << 2)); exit", "exit", "x=$'it\\'s'; exit"]);
        assert!(has(&v[1], "<<EOF", Tok::Tag) && has(&v[1], "'x'", Tok::Str), "{:?}", v[1]);
        assert!(has(&v[2], "Don't", Tok::Str) && has(&v[3], "EOF", Tok::Tag));
        for k in [4, 5, 6, 7] {
            assert!(has(&v[k], "exit", Tok::Keyword), "{k}: {:?}", v[k]);
        }
        let v = spans(&RUBY, &["x = /it's/", "puts /\"/, a / b", "s = %w(it's) + %(don't)", "t = <<~EOS", "  don't", "  EOS", "=begin", "don't", "=end", "end"]);
        assert!(has(&v[0], "/it's/", Tok::Lit) && has(&v[1], "/\"/", Tok::Lit), "{v:?}");
        assert!(has(&v[2], "%w(it's)", Tok::Str) && has(&v[2], "%(don't)", Tok::Str), "{:?}", v[2]);
        assert!(has(&v[4], "  don't", Tok::Str) && has(&v[7], "don't", Tok::Comment));
        assert!(has(&v[9], "end", Tok::Keyword), "{:?}", v[9]);
        let v = spans(&LUA, &["--[==[", "Don't ]]", "]==] local s = [=[it's]=]", "return a[b[1]]"]);
        assert!(has(&v[1], "Don't ]]", Tok::Comment) && has(&v[2], "local", Tok::Keyword) && has(&v[2], "[=[it's]=]", Tok::Str), "{v:?}");
        assert!(has(&v[3], "return", Tok::Keyword));
        let v = spans(&CSHARP, &["var s = $$\"\"\"", "  \"it's\"", "  \"\"\";", "return;"]);
        assert!(has(&v[1], "  \"it's\"", Tok::Str) && has(&v[3], "return", Tok::Keyword), "{v:?}");
        let v = spans(&C, &["#if 0", "it doesn't", "#if X", "#endif", "#else", "return;", "#endif", "#error Don't", "return;"]);
        assert!(has(&v[1], "it doesn't", Tok::Comment) && has(&v[3], "#endif", Tok::Comment), "{v:?}");
        assert!(has(&v[5], "return", Tok::Keyword) && has(&v[8], "return", Tok::Keyword), "{v:?}");
        let v = spans(&JAVASCRIPT, &["x = `a ${ /* c", " d */ y} it's`; return 1"]);
        assert!(has(&v[1], " it's`", Tok::Str) && has(&v[1], "return", Tok::Keyword), "{v:?}");
        let v = spans(&JAVASCRIPT, &["if (x) /it's/.test(s); y = (a) / b"]);
        assert!(has(&v[0], "/it's/", Tok::Lit), "{v:?}");
    }

    #[test]
    fn php_in_a_page() {
        let mut st = 0;
        let mut v = Vec::new();
        for l in ["<p>Don't</p>", "<a href=\"<?= $x ?>\" id=\"b\">it's</a>", "<?php // it ?>", "<b>x</b> <?php", "echo <<<EOT", "  don't", "  EOT;", "return 'a'; ?>", "it's <i>"] {
            let u: Vec<u16> = l.encode_utf16().collect();
            let mut out = Vec::new();
            st = php(&u, st, &mut out);
            v.push(out.iter().map(|s| (String::from_utf16_lossy(&u[s.a..s.b]), s.tok)).collect::<Vec<_>>());
        }
        assert!(has(&v[0], "p", Tok::Tag) && !v[0].iter().any(|x| x.1 == Tok::Str), "{:?}", v[0]);
        assert!(has(&v[1], "$x", Tok::Key) && has(&v[1], "id", Tok::Attr), "{:?}", v[1]);
        assert!(has(&v[2], "// it ", Tok::Comment) && has(&v[3], "b", Tok::Tag), "{v:?}");
        assert!(has(&v[5], "  don't", Tok::Str) && has(&v[7], "return", Tok::Keyword), "{v:?}");
        assert!(has(&v[8], "i", Tok::Tag), "{v:?}");
    }

    #[test]
    fn open_strings_are_issues() {
        let u: Vec<u16> = "x = \"open".encode_utf16().collect();
        let mut out = Vec::new();
        let mut issues = Vec::new();
        lex(&JAVASCRIPT, &u, 0, &mut out, Some(&mut issues));
        assert_eq!(issues, vec![(4, "This string is never closed")]);
        let u: Vec<u16> = "x = \"carried \\".encode_utf16().collect();
        issues.clear();
        let st = lex(&C, &u, 0, &mut out, Some(&mut issues));
        assert!(issues.is_empty());
        let u: Vec<u16> = "on\";".encode_utf16().collect();
        out.clear();
        assert_eq!(lex(&C, &u, st, &mut out, Some(&mut issues)), 0);
        assert!(issues.is_empty());
        assert_eq!(out[0].b, 3);
    }
}
