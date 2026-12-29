//! Parser, disassembler and minimal evaluator for 1C compiled module
//! `image` streams (protected/compiled common modules).
//!
//! Findings on real `.cf` configurations (УАТ 2.2.31.1, УПП 1.3.290.1):
//! the `.0` resource of a compiled common module is the usual legacy 1C block
//! container with two streams, `image` and `info`. The `info` stream is the
//! 15-byte V8 value `{3,2,0,"",0}` in every observed compiled module; it does
//! not carry the module/procedure names.
//!
//! The `image` stream is UTF-8 V8 serialization (with BOM) of a compiled
//! module, *not* bytecode binary and not encrypted:
//!
//! ```text
//! {1,
//!   {"Cmd",  <command count>, <entry point or 4294967295>, {opcode, arg}, ...},
//!   {"Const",<count>, {<kind>, <value>}, ...},
//!   {"Var",  <count>, {<name>, <flags>, -1}, ...},
//!   {"Proc", <count>, {<name>, <flags>, <param count>, <entry cmd>, {"Var", ...}, {"DefPrm", ...}}, ...}
//! }
//! ```
//!
//! `Cmd` is a flat stream of threaded-code instructions executed by 1C's
//! stack VM: each instruction is one `(opcode, argument)` pair. The opcode
//! numbering (0..128) and mnemonics below follow the public v8asm
//! reverse-engineering table (EvilBeaver/v8asm, opcodes documented in the
//! 2020 article "1С: Ассемблер — пишем чистый байт-код для стековой машины
//! 1С: Предприятие"). Real images use 96 of those opcodes; all of them fall
//! in the documented range 0..=128.
//!
//! `Const` kinds observed: `S` (string), `N` (number), `D` (date as numeric
//! `yyyyMMddHHmmss`). `DefPrm` (`Proc` default arguments) additionally uses
//! `B` (boolean), `U` (Undefined) and `""` (no default value).
//!
//! The parser here is pure, bounded by the shared V8 parser and validates
//! every count/index shape; malformed data is returned as `Err`, never
//! guessed. `pretty_dump` prints a readable disassembly with constant,
//! variable, procedure and jump-target annotations. `CompiledVm` evaluates a
//! deliberately small subset of procedures (constants, locals/globals,
//! assignment, arithmetic/comparison/logic, jumps, local calls, defaults,
//! return) and returns an explicit error for every unsupported opcode or
//! runtime routine instead of fabricating a result.

use super::{parse_v8_json, V8Value};

/// Stack-VM opcode mnemonics for opcodes 0..=128 (v8asm opcode table).
const OPCODE_NAMES: [&str; 129] = [
    "Nop",                 // 0
    "LineNum",             // 1
    "LdVar",               // 2
    "LdLoc",               // 3
    "LdConst",             // 4
    "LdRet",               // 5
    "LdFalse",             // 6
    "LdTrue",              // 7
    "LdUndef",             // 8
    "LdNull",              // 9
    "LdNone",              // 10
    "Unknown",             // 11
    "LdProp",              // 12
    "LdIndex",             // 13
    "Iter",                // 14
    "Next",                // 15
    "Assign",              // 16
    "Ret",                 // 17
    "ArgNum",              // 18
    "CallLoc",             // 19
    "CallProc",            // 20
    "CallFunc",            // 21
    "End",                 // 22
    "Minus",               // 23
    "Add",                 // 24
    "Sub",                 // 25
    "Mul",                 // 26
    "Div",                 // 27
    "Mod",                 // 28
    "Not",                 // 29
    "And",                 // 30
    "Or",                  // 31
    "Unused",              // 32
    "Cmp",                 // 33
    "Ne",                  // 34
    "Gt",                  // 35
    "Lt",                  // 36
    "Gte",                 // 37
    "Lte",                 // 38
    "Jmp",                 // 39
    "JmpFalse",            // 40
    "JmpTrue",             // 41
    "Goto",                // 42
    "Inc",                 // 43
    "BeginTry",            // 44
    "BlckEnd",             // 45
    "EndTry",              // 46
    "Raise",               // 47
    "PutTmp",              // 48
    "LdTmp",               // 49
    "PopTmp",              // 50
    "New",                 // 51
    "Exec",                // 52
    "СтрДлина",            // 53
    "СокрЛ",               // 54
    "СокрП",               // 55
    "СокрЛП",              // 56
    "Лев",                 // 57
    "Прав",                // 58
    "Сред",                // 59
    "Найти",               // 60
    "Врег",                // 61
    "Нрег",                // 62
    "Символ",              // 63
    "КодСимвола",          // 64
    "ПустаяСтрока",        // 65
    "Цел",                 // 66
    "Окр",                 // 67
    "Окр",                 // 68
    "Булево",              // 69
    "Число",               // 70
    "Строка",              // 71
    "Дата",                // 72
    "Дата",                // 73
    "Дата",                // 74
    "ДобавитьМесяц",       // 75
    "НачалоМесяца",        // 76
    "КонецМесяца",         // 77
    "НачалоКвартала",      // 78
    "КонецКвартала",       // 79
    "НачалоГода",          // 80
    "КонецГода",           // 81
    "Год",                 // 82
    "Месяц",               // 83
    "День",                // 84
    "Час",                 // 85
    "Минута",              // 86
    "Секунда",             // 87
    "ДеньГода",            // 88
    "НеделяГода",          // 89
    "ДеньНедели",          // 90
    "НачалоНедели",        // 91
    "КонецНедели",         // 92
    "НачалоДня",           // 93
    "КонецДня",            // 94
    "НачалоЧаса",          // 95
    "КонецЧаса",           // 96
    "НачалоМинуты",        // 97
    "КонецМинуты",         // 98
    "ТекущаяДата",         // 99
    "СтрЗаменить",         // 100
    "СтрЧислоСтрок",       // 101
    "СтрПолучитьСтроку",   // 102
    "Мин",                 // 103
    "Макс",                // 104
    "СтрЧислоВхождений",   // 105
    "ОписаниеОшибки",      // 106
    "ТипЗнч",              // 107
    "Тип",                 // 108
    "Вычислить",           // 109
    "Формат",              // 110
    "Новый",               // 111
    "ACos",                // 112
    "ASin",                // 113
    "ATan",                // 114
    "Cos",                 // 115
    "Exp",                 // 116
    "Log",                 // 117
    "Log10",               // 118
    "Pow",                 // 119
    "Sin",                 // 120
    "Sqrt",                // 121
    "Tan",                 // 122
    "ДобавитьОбработчик",  // 123
    "ДобавитьОбработчик",  // 124
    "УдалитьОбработчик",   // 125
    "УдалитьОбработчик",   // 126
    "ТРег",                // 127
    "ИнформацияОбОшибке",  // 128
];

/// Mnemonic of a stack-VM opcode, if it is in the documented 0..=128 range.
pub fn opcode_name(opcode: u32) -> Option<&'static str> {
    OPCODE_NAMES.get(opcode as usize).copied()
}

/// One `(opcode, argument)` instruction in the module's `Cmd` stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledCommand {
    pub opcode: u32,
    pub arg: i64,
}

impl CompiledCommand {
    /// Documented mnemonic, or `None` for an opcode outside 0..=128.
    pub fn name(&self) -> Option<&'static str> {
        opcode_name(self.opcode)
    }

    pub fn mnemonic(&self) -> String {
        self.name()
            .map(str::to_string)
            .unwrap_or_else(|| format!("Op{}", self.opcode))
    }
}

/// A constant / default-value record from the `Const` or `DefPrm` section.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledConst {
    /// `{""}` — parameter has no default value (only in `DefPrm`).
    NoValue,
    /// `{"S", "text"}`.
    String(String),
    /// `{"N", <number>}`.
    Number(f64),
    /// `{"B", 0|1}` (accepts a V8 boolean as well).
    Bool(bool),
    /// `{"D", <yyyymmddhhmmss>}`.
    Date(i64),
    /// `{"L", ...}` — Null.
    Null,
    /// `{"U", ...}` — Неопределено.
    Undefined,
    /// Any other well-formed constant record, preserved verbatim for
    /// inspection instead of being guessed.
    Other { kind: String, raw: String },
}

impl CompiledConst {
    /// Serialized type tag as stored in the image.
    pub fn kind_tag(&self) -> &str {
        match self {
            CompiledConst::NoValue => "",
            CompiledConst::String(_) => "S",
            CompiledConst::Number(_) => "N",
            CompiledConst::Bool(_) => "B",
            CompiledConst::Date(_) => "D",
            CompiledConst::Null => "L",
            CompiledConst::Undefined => "U",
            CompiledConst::Other { kind, .. } => kind,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            CompiledConst::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            CompiledConst::Number(n) => Some(*n),
            _ => None,
        }
    }
}

impl std::fmt::Display for CompiledConst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompiledConst::NoValue => f.write_str("<нет значения>"),
            CompiledConst::String(s) => write!(f, "{:?}", s),
            CompiledConst::Number(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    write!(f, "{}", *n as i64)
                } else {
                    write!(f, "{}", n)
                }
            }
            CompiledConst::Bool(true) => f.write_str("Истина"),
            CompiledConst::Bool(false) => f.write_str("Ложь"),
            CompiledConst::Date(d) => write!(f, "Дата({})", d),
            CompiledConst::Null => f.write_str("Null"),
            CompiledConst::Undefined => f.write_str("Неопределено"),
            CompiledConst::Other { kind, raw } => {
                if raw.is_empty() {
                    write!(f, "Const<{}>", kind)
                } else {
                    write!(f, "Const<{}>({})", kind, raw)
                }
            }
        }
    }
}

/// A module-level (`Var` section) or procedure-local variable record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledVar {
    pub name: String,
    pub flags: u32,
    /// Third field observed as `-1` for every real variable.
    pub extra: i64,
}

impl CompiledVar {
    /// Bit 0: local (procedure) variable; module-level variables have bit 1.
    pub fn is_local(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Bit 2: method parameter.
    pub fn is_parameter(&self) -> bool {
        self.flags & 4 != 0
    }

    /// Bit 3: parameter passed by value (`Знач`).
    pub fn is_by_value(&self) -> bool {
        self.flags & 8 != 0
    }

    /// Bit 4: exported.
    pub fn is_exported(&self) -> bool {
        self.flags & 16 != 0
    }
}

/// A `Proc` section record: procedure/function declaration and its metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledProc {
    pub name: String,
    /// Bit 0 function (otherwise procedure), bit 4 export, bit 5 external
    /// platform routine (no body; e.g. `НСтр`, `ЗначениеЗаполнено`).
    pub flags: u32,
    pub param_count: usize,
    /// Start command index for compiled routines; `0` for external ones.
    pub entry: u32,
    /// Parameter + local variables from the nested `Var` section.
    pub locals: Vec<CompiledVar>,
    /// Default parameter values from the nested `DefPrm` section; empty when
    /// the routine has no `DefPrm` record (observed for `param_count == 0`
    /// and for external routines).
    pub defaults: Vec<CompiledConst>,
}

impl CompiledProc {
    pub fn is_function(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn is_procedure(&self) -> bool {
        !self.is_function()
    }

    pub fn is_exported(&self) -> bool {
        self.flags & 16 != 0
    }

    pub fn is_external(&self) -> bool {
        self.flags & 32 != 0
    }

    /// Parameter names recovered from the leading `param_count` local
    /// variables (parameters are the first locals flagged with bit 2).
    pub fn parameter_names(&self) -> Vec<&str> {
        let flagged: Vec<&str> = self
            .locals
            .iter()
            .filter(|v| v.is_parameter())
            .take(self.param_count)
            .map(|v| v.name.as_str())
            .collect();
        if flagged.len() == self.param_count {
            return flagged;
        }
        self.locals
            .iter()
            .take(self.param_count)
            .map(|v| v.name.as_str())
            .collect()
    }

    fn parameter_slots(&self) -> Vec<usize> {
        let flagged: Vec<usize> = self
            .locals
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_parameter())
            .map(|(i, _)| i)
            .take(self.param_count)
            .collect();
        if flagged.len() == self.param_count {
            return flagged;
        }
        (0..self.param_count.min(self.locals.len())).collect()
    }

    /// Recovered BSL-style signature (`Функция Имя(a, b) Экспорт`). External
    /// routines have no `Var` names, so missing parameter names are rendered
    /// as `argN`.
    pub fn signature(&self) -> String {
        let kind = if self.is_function() {
            "Функция"
        } else {
            "Процедура"
        };
        let export = if self.is_exported() {
            " Экспорт"
        } else {
            ""
        };
        let names = self.parameter_names();
        let params: Vec<String> = (0..self.param_count)
            .map(|i| {
                names
                    .get(i)
                    .map(|s| (*s).to_string())
                    .unwrap_or_else(|| format!("arg{}", i + 1))
            })
            .collect();
        format!("{} {}({}){}", kind, self.name, params.join(", "), export)
    }
}

/// The `info` stream stored next to `image` in a compiled module container.
/// On all 24 observed real compiled modules it is `{3,2,0,"",0}`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledInfo {
    /// V8 text without the BOM / trailing whitespace.
    pub text: String,
    pub value: V8Value,
}

impl CompiledInfo {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let raw = std::str::from_utf8(bytes)
            .map_err(|e| format!("compiled module info stream is not UTF-8: {e}"))?;
        let text = raw.trim_start_matches('\u{feff}').trim().to_string();
        let value = parse_v8_json(&text)
            .map_err(|e| format!("compiled module info stream V8 parse: {e}"))?;
        Ok(CompiledInfo { text, value })
    }

    /// Format version marker (first element of the info list, observed `3`).
    pub fn format_version(&self) -> Option<i64> {
        self.value.as_list()?.first().and_then(as_i64)
    }

    /// Module kind marker (second element, observed `2` for compiled common
    /// module resources).
    pub fn module_kind(&self) -> Option<i64> {
        self.value.as_list()?.get(1).and_then(as_i64)
    }
}

/// Summary counters for a parsed compiled module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompiledModuleCounts {
    pub commands: usize,
    pub consts: usize,
    pub vars: usize,
    pub procs: usize,
    pub compiled_procs: usize,
    pub external_procs: usize,
    pub proc_locals: usize,
    pub proc_params: usize,
}

/// Parsed compiled module `image` stream.
#[derive(Debug, Clone, PartialEq)]
pub struct CompiledModule {
    pub version: i64,
    /// Module entry point (`4294967295` / absent on all observed modules).
    pub entry_point: Option<usize>,
    pub commands: Vec<CompiledCommand>,
    pub consts: Vec<CompiledConst>,
    pub vars: Vec<CompiledVar>,
    pub procs: Vec<CompiledProc>,
    pub info: Option<CompiledInfo>,
}

impl CompiledModule {
    /// Parse an `image` stream: UTF-8 V8 text (BOM optional).
    pub fn from_image_bytes(raw: &[u8]) -> Result<Self, String> {
        let text = std::str::from_utf8(raw)
            .map_err(|e| format!("compiled module image is not UTF-8: {e}"))?;
        let value = parse_v8_json(text)
            .map_err(|e| format!("compiled module image V8 parse: {e}"))?;
        Self::from_v8(&value)
    }

    /// Parse an `image` stream together with the optional `info` stream from
    /// the same module container.
    pub fn from_image_with_info(image: &[u8], info: Option<&[u8]>) -> Result<Self, String> {
        let info = match info {
            Some(bytes) if !bytes.is_empty() => Some(CompiledInfo::from_bytes(bytes)?),
            _ => None,
        };
        let mut module = Self::from_image_bytes(image)?;
        module.info = info;
        Ok(module)
    }

    /// Parse an already decoded V8 value as a compiled module image.
    pub fn from_v8(value: &V8Value) -> Result<Self, String> {
        let root = value
            .as_list()
            .ok_or_else(|| "compiled module image root must be a list".to_string())?;
        if root.is_empty() {
            return Err("compiled module image root is empty".to_string());
        }
        let version = as_i64(&root[0])
            .ok_or_else(|| "compiled module image version must be an integer".to_string())?;
        if version != 1 {
            return Err(format!(
                "unsupported compiled module image version {}",
                version
            ));
        }
        let mut commands: Option<Vec<CompiledCommand>> = None;
        let mut consts: Option<Vec<CompiledConst>> = None;
        let mut vars: Option<Vec<CompiledVar>> = None;
        let mut procs: Option<Vec<CompiledProc>> = None;
        let mut entry_point: Option<usize> = None;

        for (index, section) in root.iter().enumerate().skip(1) {
            let list = section
                .as_list()
                .ok_or_else(|| format!("compiled module section #{} must be a list", index))?;
            let tag = list
                .first()
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("compiled module section #{} has no name", index))?;
            match tag {
                "Cmd" => {
                    if commands.is_some() {
                        return Err("duplicate Cmd section in compiled module".to_string());
                    }
                    if list.len() < 3 {
                        return Err(
                            "Cmd section must contain count, entry point and instructions"
                                .to_string(),
                        );
                    }
                    let count = as_usize(&list[1], "Cmd count")?;
                    let raw_entry = as_i64(&list[2])
                        .ok_or_else(|| "Cmd entry point must be an integer".to_string())?;
                    if raw_entry < 0 || raw_entry > u32::MAX as i64 {
                        return Err(format!("Cmd entry point out of range: {}", raw_entry));
                    }
                    let items = &list[3..];
                    if items.len() != count {
                        return Err(format!(
                            "Cmd count mismatch: header says {}, found {} instructions",
                            count,
                            items.len()
                        ));
                    }
                    let mut parsed = Vec::with_capacity(count);
                    for (ci, item) in items.iter().enumerate() {
                        let pair = item.as_list().ok_or_else(|| {
                            format!("Cmd instruction #{} must be a list", ci)
                        })?;
                        if pair.len() != 2 {
                            return Err(format!(
                                "Cmd instruction #{} must have 2 fields, got {}",
                                ci,
                                pair.len()
                            ));
                        }
                        let opcode = as_i64(&pair[0]).ok_or_else(|| {
                            format!("Cmd instruction #{} opcode must be an integer", ci)
                        })?;
                        if opcode < 0 || opcode > u32::MAX as i64 {
                            return Err(format!(
                                "Cmd instruction #{} opcode out of range: {}",
                                ci, opcode
                            ));
                        }
                        let arg = as_i64(&pair[1]).ok_or_else(|| {
                            format!("Cmd instruction #{} argument must be an integer", ci)
                        })?;
                        parsed.push(CompiledCommand {
                            opcode: opcode as u32,
                            arg,
                        });
                    }
                    if raw_entry != u32::MAX as i64 {
                        entry_point = Some(raw_entry as usize);
                    }
                    commands = Some(parsed);
                }
                "Const" => {
                    if consts.is_some() {
                        return Err("duplicate Const section in compiled module".to_string());
                    }
                    consts = Some(parse_const_section(list)?);
                }
                "Var" => {
                    if vars.is_some() {
                        return Err("duplicate Var section in compiled module".to_string());
                    }
                    vars = Some(parse_var_section(list, "module Var")?);
                }
                "Proc" => {
                    if procs.is_some() {
                        return Err("duplicate Proc section in compiled module".to_string());
                    }
                    procs = Some(parse_proc_section(list)?);
                }
                other => {
                    return Err(format!(
                        "unknown compiled module section `{}` at index {}",
                        other, index
                    ));
                }
            }
        }

        let commands = commands.ok_or_else(|| "compiled module has no Cmd section".to_string())?;
        let consts = consts.unwrap_or_default();
        let vars = vars.unwrap_or_default();
        let procs = procs.unwrap_or_default();

        if let Some(entry) = entry_point {
            if entry >= commands.len() {
                return Err(format!(
                    "compiled module entry point {} is outside the {} command stream",
                    entry,
                    commands.len()
                ));
            }
        }
        for (index, proc) in procs.iter().enumerate() {
            if proc.is_external() {
                continue;
            }
            if proc.entry as usize >= commands.len() {
                return Err(format!(
                    "procedure #{} `{}` entry {} is outside the {} command stream",
                    index,
                    proc.name,
                    proc.entry,
                    commands.len()
                ));
            }
            if proc.locals.len() < proc.param_count {
                return Err(format!(
                    "procedure `{}` declares {} parameters but has {} local variables",
                    proc.name,
                    proc.param_count,
                    proc.locals.len()
                ));
            }
            if proc.defaults.len() != proc.param_count {
                return Err(format!(
                    "procedure `{}` has {} parameters but {} default values",
                    proc.name,
                    proc.param_count,
                    proc.defaults.len()
                ));
            }
        }

        Ok(CompiledModule {
            version,
            entry_point,
            commands,
            consts,
            vars,
            procs,
            info: None,
        })
    }

    pub fn counts(&self) -> CompiledModuleCounts {
        let compiled_procs = self.procs.iter().filter(|p| !p.is_external()).count();
        CompiledModuleCounts {
            commands: self.commands.len(),
            consts: self.consts.len(),
            vars: self.vars.len(),
            procs: self.procs.len(),
            compiled_procs,
            external_procs: self.procs.len() - compiled_procs,
            proc_locals: self.procs.iter().map(|p| p.locals.len()).sum(),
            proc_params: self.procs.iter().map(|p| p.param_count).sum(),
        }
    }

    /// One-line human-readable summary.
    pub fn summary_line(&self) -> String {
        let c = self.counts();
        let entry = self
            .entry_point
            .map(|e| e.to_string())
            .unwrap_or_else(|| "нет".to_string());
        format!(
            "CompiledModule v{}: {} cmds, {} consts, {} vars, {} procs ({} compiled, {} external), entry={}",
            self.version,
            c.commands,
            c.consts,
            c.vars,
            c.procs,
            c.compiled_procs,
            c.external_procs,
            entry
        )
    }

    /// Finds a procedure/function by name (case-insensitive).
    pub fn procedure(&self, name: &str) -> Option<&CompiledProc> {
        let want = name.trim();
        self.procs
            .iter()
            .find(|p| crate::meta::eq_ignore_case(&p.name, want))
    }

    pub fn procedure_index(&self, name: &str) -> Option<usize> {
        let want = name.trim();
        self.procs
            .iter()
            .position(|p| crate::meta::eq_ignore_case(&p.name, want))
    }

    /// Command range `[start, end)` belonging to compiled procedure `index`.
    /// The end is the next compiled procedure entry or the end of the stream.
    pub fn body_range(&self, index: usize) -> Option<std::ops::Range<usize>> {
        let proc = self.procs.get(index)?;
        if proc.is_external() {
            return None;
        }
        let start = proc.entry as usize;
        if start >= self.commands.len() {
            return None;
        }
        let end = self
            .procs
            .iter()
            .filter(|p| !p.is_external())
            .map(|p| p.entry as usize)
            .filter(|&entry| entry > start)
            .min()
            .unwrap_or(self.commands.len());
        Some(start..end.max(start))
    }

    pub fn body(&self, index: usize) -> Option<&[CompiledCommand]> {
        let range = self.body_range(index)?;
        self.commands.get(range)
    }

    /// Readable disassembly of the whole module: summary, `info`, constants,
    /// module variables and per-procedure annotated instructions.
    pub fn pretty_dump(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "{}", self.summary_line());
        if let Some(info) = &self.info {
            let _ = writeln!(out, "info: {}", info.text);
        }
        if !self.consts.is_empty() {
            let _ = writeln!(out, "Const ({}):", self.consts.len());
            for (i, c) in self.consts.iter().enumerate() {
                let _ = writeln!(out, "  [{}] {} {}", i, c.kind_tag(), c);
            }
        }
        if !self.vars.is_empty() {
            let _ = writeln!(out, "Var ({}):", self.vars.len());
            for (i, v) in self.vars.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "  [{}] {} flags={} (0x{:x}) extra={}",
                    i, v.name, v.flags, v.flags, v.extra
                );
            }
        }
        let mut order: Vec<usize> = (0..self.procs.len()).collect();
        order.sort_by_key(|&i| {
            (
                self.procs[i].is_external(),
                if self.procs[i].is_external() {
                    0
                } else {
                    self.procs[i].entry as usize
                },
                i,
            )
        });
        for idx in order {
            let proc = &self.procs[idx];
            if proc.is_external() {
                let _ = writeln!(
                    out,
                    "Proc[{}] {} [внешняя, без тела]",
                    idx,
                    proc.signature()
                );
                continue;
            }
            let range = self.body_range(idx).unwrap_or(0..0);
            let _ = writeln!(
                out,
                "Proc[{}] {} @{}..{}",
                idx,
                proc.signature(),
                range.start,
                range.end
            );
            for ip in range {
                let cmd = self.commands[ip];
                let mut line = format!(
                    "  {:5}: {:<16} {:<6}",
                    ip,
                    cmd.mnemonic(),
                    cmd.arg
                );
                if let Some(note) = self.annotate_command(idx, cmd) {
                    line.push_str(" ; ");
                    line.push_str(&note);
                }
                let _ = writeln!(out, "{}", line);
            }
        }
        out
    }

    /// Alias kept for callers that expect a plain `dump()` method.
    pub fn dump(&self) -> String {
        self.pretty_dump()
    }

    fn annotate_command(
        &self,
        proc_index: usize,
        cmd: CompiledCommand,
    ) -> Option<String> {
        let const_at = |index: i64| -> Option<&CompiledConst> {
            if index < 0 {
                return None;
            }
            self.consts.get(index as usize)
        };
        let const_label = |index: i64| -> Option<String> {
            let c = const_at(index)?;
            match c {
                CompiledConst::String(s) => Some(format!("{:?}", s)),
                other => Some(other.to_string()),
            }
        };
        match cmd.opcode {
            1 => Some(format!("строка {}", cmd.arg)),
            2 => self
                .vars
                .get(usize::try_from(cmd.arg).ok()?)
                .map(|v| format!("global {}", v.name)),
            3 => self
                .procs
                .get(proc_index)
                .and_then(|p| p.locals.get(usize::try_from(cmd.arg).ok()?))
                .map(|v| format!("local {}", v.name)),
            4 => const_label(cmd.arg),
            12 | 20 | 21 | 51 => const_label(cmd.arg),
            19 => self.procs.get(usize::try_from(cmd.arg).ok()?).map(|p| {
                if p.is_external() {
                    format!("external `{}`", p.name)
                } else {
                    format!("`{}`", p.name)
                }
            }),
            30 | 31 | 39 | 40 | 41 | 42 | 44 => Some(format!("-> {}", cmd.arg)),
            45 => Some(format!("unwind {}", cmd.arg)),
            22 => Some("end".to_string()),
            _ => None,
        }
    }

    /// Convenience evaluator call using a fresh VM (fresh module globals).
    pub fn eval_proc(
        &self,
        name: &str,
        args: &[CompiledValue],
    ) -> Result<CompiledValue, CompiledEvalError> {
        let mut vm = CompiledVm::new(self);
        vm.call(name, args)
    }
}

fn as_i64(value: &V8Value) -> Option<i64> {
    let n = value.as_f64()?;
    if !n.is_finite() || n.fract() != 0.0 || n < i64::MIN as f64 || n > i64::MAX as f64 {
        return None;
    }
    Some(n as i64)
}

fn as_usize(value: &V8Value, what: &str) -> Result<usize, String> {
    let n = as_i64(value).ok_or_else(|| format!("{} must be an integer", what))?;
    if n < 0 {
        return Err(format!("{} must not be negative (got {})", what, n));
    }
    usize::try_from(n).map_err(|_| format!("{} out of range: {}", what, n))
}

fn parse_const_section(list: &[V8Value]) -> Result<Vec<CompiledConst>, String> {
    if list.len() < 2 {
        return Err("Const section is missing its count".to_string());
    }
    let count = as_usize(&list[1], "Const count")?;
    let items = &list[2..];
    if items.len() != count {
        return Err(format!(
            "Const count mismatch: header says {}, found {} constants",
            count,
            items.len()
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| parse_const(item, &format!("Const[{}]", i)))
        .collect()
}

fn parse_const(value: &V8Value, what: &str) -> Result<CompiledConst, String> {
    let list = value
        .as_list()
        .ok_or_else(|| format!("{} must be a list", what))?;
    if list.is_empty() {
        return Err(format!("{} is empty", what));
    }
    let kind = list
        .first()
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("{} type tag must be a string", what))?;
    let payload = |index: usize| -> Option<&V8Value> { list.get(index) };
    match kind {
        "" => {
            if list.len() > 2 {
                return Err(format!("{} no-value record has extra fields", what));
            }
            Ok(CompiledConst::NoValue)
        }
        "S" => match payload(1).and_then(|v| v.as_str()) {
            Some(s) if list.len() == 2 => Ok(CompiledConst::String(s.to_string())),
            _ => Err(format!("{} string constant has an invalid value", what)),
        },
        "N" => {
            let n = payload(1)
                .and_then(|v| v.as_f64())
                .ok_or_else(|| format!("{} number constant has a non-number value", what))?;
            if list.len() != 2 {
                return Err(format!("{} number constant has extra fields", what));
            }
            Ok(CompiledConst::Number(n))
        }
        "B" => {
            let raw = payload(1)
                .ok_or_else(|| format!("{} boolean constant has no value", what))?;
            let b = match raw {
                V8Value::Bool(b) => *b,
                V8Value::Num(n) => *n != 0.0,
                _ => return Err(format!("{} boolean constant has an invalid value", what)),
            };
            if list.len() != 2 {
                return Err(format!("{} boolean constant has extra fields", what));
            }
            Ok(CompiledConst::Bool(b))
        }
        "D" => {
            let raw = payload(1)
                .ok_or_else(|| format!("{} date constant has no value", what))?;
            let date = match raw {
                V8Value::Num(_) => as_i64(raw)
                    .ok_or_else(|| format!("{} date constant must be an integer", what))?,
                V8Value::Str(s) => s
                    .parse::<i64>()
                    .map_err(|_| format!("{} date constant is not numeric: {:?}", what, s))?,
                _ => return Err(format!("{} date constant has an invalid value", what)),
            };
            if list.len() != 2 {
                return Err(format!("{} date constant has extra fields", what));
            }
            Ok(CompiledConst::Date(date))
        }
        "L" => {
            if list.len() > 2 {
                return Err(format!("{} Null constant has extra fields", what));
            }
            Ok(CompiledConst::Null)
        }
        "U" => {
            if list.len() > 2 {
                return Err(format!("{} Undefined constant has extra fields", what));
            }
            Ok(CompiledConst::Undefined)
        }
        other => {
            let raw = list[1..]
                .iter()
                .map(debug_value)
                .collect::<Vec<_>>()
                .join(", ");
            Ok(CompiledConst::Other {
                kind: other.to_string(),
                raw,
            })
        }
    }
}

fn debug_value(value: &V8Value) -> String {
    match value {
        V8Value::Str(s) => format!("{:?}", s),
        V8Value::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                format!("{}", n)
            }
        }
        V8Value::Bool(b) => b.to_string(),
        V8Value::Atom(s) => s.clone(),
        V8Value::List(items) => format!(
            "{{{}}}",
            items.iter().map(debug_value).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn parse_var_section(list: &[V8Value], what: &str) -> Result<Vec<CompiledVar>, String> {
    if list.len() < 2 {
        return Err(format!("{} section is missing its count", what));
    }
    let count = as_usize(&list[1], &format!("{} count", what))?;
    let items = &list[2..];
    if items.len() != count {
        return Err(format!(
            "{} count mismatch: header says {}, found {} variables",
            what,
            count,
            items.len()
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| parse_var(item, &format!("{}[{}]", what, i)))
        .collect()
}

fn parse_var(value: &V8Value, what: &str) -> Result<CompiledVar, String> {
    let list = value
        .as_list()
        .ok_or_else(|| format!("{} must be a list", what))?;
    if list.len() < 2 || list.len() > 3 {
        return Err(format!(
            "{} must have 2 or 3 fields, got {}",
            what,
            list.len()
        ));
    }
    let name = list[0]
        .as_str()
        .ok_or_else(|| format!("{} name must be a string", what))?
        .to_string();
    let flags = as_i64(&list[1]).ok_or_else(|| format!("{} flags must be an integer", what))?;
    if flags < 0 || flags > u32::MAX as i64 {
        return Err(format!("{} flags out of range: {}", what, flags));
    }
    let extra = match list.get(2) {
        Some(v) => as_i64(v).ok_or_else(|| format!("{} extra field must be an integer", what))?,
        None => -1,
    };
    Ok(CompiledVar {
        name,
        flags: flags as u32,
        extra,
    })
}

fn parse_proc_section(list: &[V8Value]) -> Result<Vec<CompiledProc>, String> {
    if list.len() < 2 {
        return Err("Proc section is missing its count".to_string());
    }
    let count = as_usize(&list[1], "Proc count")?;
    let items = &list[2..];
    if items.len() != count {
        return Err(format!(
            "Proc count mismatch: header says {}, found {} procedures",
            count,
            items.len()
        ));
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| parse_proc(item, &format!("Proc[{}]", i)))
        .collect()
}

fn parse_proc(value: &V8Value, what: &str) -> Result<CompiledProc, String> {
    let list = value
        .as_list()
        .ok_or_else(|| format!("{} must be a list", what))?;
    if list.len() < 4 {
        return Err(format!(
            "{} must have at least 4 header fields, got {}",
            what,
            list.len()
        ));
    }
    let name = list[0]
        .as_str()
        .ok_or_else(|| format!("{} name must be a string", what))?
        .to_string();
    if name.is_empty() {
        return Err(format!("{} name is empty", what));
    }
    let flags_i = as_i64(&list[1]).ok_or_else(|| format!("{} flags must be an integer", what))?;
    if flags_i < 0 || flags_i > u32::MAX as i64 {
        return Err(format!("{} flags out of range: {}", what, flags_i));
    }
    let param_count = as_usize(&list[2], &format!("{} parameter count", what))?;
    let entry_i = as_i64(&list[3]).ok_or_else(|| format!("{} entry must be an integer", what))?;
    if entry_i < 0 || entry_i > u32::MAX as i64 {
        return Err(format!("{} entry out of range: {}", what, entry_i));
    }
    let mut locals: Option<Vec<CompiledVar>> = None;
    let mut defaults: Option<Vec<CompiledConst>> = None;
    for (index, extra) in list.iter().enumerate().skip(4) {
        let extra_list = extra
            .as_list()
            .ok_or_else(|| format!("{} field #{} must be a list", what, index))?;
        let tag = extra_list
            .first()
            .and_then(|v| v.as_str())
            .ok_or_else(|| format!("{} field #{} has no name", what, index))?;
        match tag {
            "Var" => {
                if locals.is_some() {
                    return Err(format!("{} has duplicate Var section", what));
                }
                locals = Some(parse_var_section(extra_list, &format!("{} Var", what))?);
            }
            "DefPrm" => {
                if defaults.is_some() {
                    return Err(format!("{} has duplicate DefPrm section", what));
                }
                if extra_list.len() < 2 {
                    return Err(format!("{} DefPrm section is missing its count", what));
                }
                let count = as_usize(&extra_list[1], &format!("{} DefPrm count", what))?;
                let items = &extra_list[2..];
                if items.len() != count {
                    return Err(format!(
                        "{} DefPrm count mismatch: header says {}, found {} defaults",
                        what,
                        count,
                        items.len()
                    ));
                }
                let parsed = items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| parse_const(item, &format!("{} DefPrm[{}]", what, i)))
                    .collect::<Result<Vec<_>, _>>()?;
                defaults = Some(parsed);
            }
            other => {
                return Err(format!(
                    "{} has unknown field `{}` at index {}",
                    what, other, index
                ));
            }
        }
    }
    Ok(CompiledProc {
        name,
        flags: flags_i as u32,
        param_count,
        entry: entry_i as u32,
        locals: locals.unwrap_or_default(),
        defaults: defaults.unwrap_or_default(),
    })
}

/// Runtime value of the minimal compiled-module evaluator.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledValue {
    Undefined,
    Null,
    Empty,
    Bool(bool),
    Number(f64),
    String(String),
    Date(i64),
    /// Opaque host-managed value handle. The VM never inspects internals;
    /// all operations are delegated to [`CompiledHost`].
    HostRef(u64),
    /// Ordered collection (minimal support for iterators / host round-trips).
    Array(Vec<CompiledValue>),
    /// Opaque iterator handle allocated by `Iter` inside the VM.
    Iterator(u64),
}

impl CompiledValue {
    fn from_const(value: &CompiledConst) -> Result<Self, CompiledEvalError> {
        match value {
            CompiledConst::NoValue | CompiledConst::Undefined => Ok(CompiledValue::Undefined),
            CompiledConst::String(s) => Ok(CompiledValue::String(s.clone())),
            CompiledConst::Number(n) => Ok(CompiledValue::Number(*n)),
            CompiledConst::Bool(b) => Ok(CompiledValue::Bool(*b)),
            CompiledConst::Date(d) => Ok(CompiledValue::Date(*d)),
            CompiledConst::Null => Ok(CompiledValue::Null),
            CompiledConst::Other { kind, .. } => Err(CompiledEvalError::UnsupportedConstant {
                kind: kind.clone(),
            }),
        }
    }

    fn display_1c(&self) -> String {
        match self {
            CompiledValue::Undefined => "Неопределено".to_string(),
            CompiledValue::Null => "Null".to_string(),
            CompiledValue::Empty => String::new(),
            CompiledValue::Bool(true) => "Истина".to_string(),
            CompiledValue::Bool(false) => "Ложь".to_string(),
            CompiledValue::Number(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    format!("{}", *n as i64)
                } else {
                    format!("{}", n)
                }
            }
            CompiledValue::String(s) => s.clone(),
            CompiledValue::Date(d) => d.to_string(),
            CompiledValue::HostRef(id) => format!("<host:{}>", id),
            CompiledValue::Array(items) => format!("<array:{}>", items.len()),
            CompiledValue::Iterator(id) => format!("<iterator:{}>", id),
        }
    }
}

/// Errors returned by the minimal compiled-module evaluator. Every
/// unsupported instruction/routine is an explicit error, never a made-up
/// result.
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledEvalError {
    UnknownProcedure {
        name: String,
    },
    UnsupportedRoutine {
        name: String,
    },
    UnsupportedMethod {
        method: String,
    },
    UnsupportedOpcode {
        opcode: u32,
        mnemonic: String,
        at: usize,
    },
    UnsupportedConstant {
        kind: String,
    },
    MissingArgNum {
        at: usize,
    },
    Arity {
        name: String,
        expected: usize,
        got: usize,
    },
    BadConstIndex {
        at: usize,
        index: i64,
    },
    BadLocalIndex {
        at: usize,
        index: i64,
    },
    BadGlobalIndex {
        at: usize,
        index: i64,
    },
    BadProcedureIndex {
        at: usize,
        index: i64,
    },
    BadJumpTarget {
        at: usize,
        target: i64,
        len: usize,
    },
    StackUnderflow {
        at: usize,
        need: usize,
        have: usize,
    },
    InvalidAssignTarget {
        at: usize,
    },
    TypeError {
        at: usize,
        op: &'static str,
        detail: String,
    },
    DivisionByZero {
        at: usize,
    },
    StepLimitExceeded {
        limit: usize,
    },
    RecursionLimitExceeded {
        limit: usize,
    },
    FellOffEnd {
        at: usize,
    },
    Host {
        at: usize,
        message: String,
    },
    UnsupportedTarget {
        at: usize,
        op: &'static str,
    },
}

impl std::fmt::Display for CompiledEvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompiledEvalError::UnknownProcedure { name } => {
                write!(f, "procedure/function `{}` not found in compiled module", name)
            }
            CompiledEvalError::UnsupportedRoutine { name } => write!(
                f,
                "external/platform routine `{}` is not supported by the compiled-module evaluator",
                name
            ),
            CompiledEvalError::UnsupportedMethod { method } => write!(
                f,
                "method call .{}() is not supported by the compiled-module evaluator",
                method
            ),
            CompiledEvalError::UnsupportedOpcode {
                opcode,
                mnemonic,
                at,
            } => write!(
                f,
                "unsupported opcode {} ({}) at command {}",
                opcode, mnemonic, at
            ),
            CompiledEvalError::UnsupportedConstant { kind } => {
                write!(f, "unsupported constant kind `{}`", kind)
            }
            CompiledEvalError::MissingArgNum { at } => {
                write!(f, "call at command {} has no preceding ArgNum", at)
            }
            CompiledEvalError::Arity {
                name,
                expected,
                got,
            } => write!(
                f,
                "procedure `{}` expects {} argument(s), got {}",
                name, expected, got
            ),
            CompiledEvalError::BadConstIndex { at, index } => {
                write!(f, "constant index {} out of range at command {}", index, at)
            }
            CompiledEvalError::BadLocalIndex { at, index } => {
                write!(f, "local variable index {} out of range at command {}", index, at)
            }
            CompiledEvalError::BadGlobalIndex { at, index } => {
                write!(f, "global variable index {} out of range at command {}", index, at)
            }
            CompiledEvalError::BadProcedureIndex { at, index } => {
                write!(f, "procedure index {} out of range at command {}", index, at)
            }
            CompiledEvalError::BadJumpTarget { at, target, len } => write!(
                f,
                "jump target {} out of range ({} commands) at command {}",
                target, len, at
            ),
            CompiledEvalError::StackUnderflow { at, need, have } => write!(
                f,
                "stack underflow at command {}: need {}, have {}",
                at, need, have
            ),
            CompiledEvalError::InvalidAssignTarget { at } => {
                write!(f, "assignment target at command {} is not a variable", at)
            }
            CompiledEvalError::TypeError { at, op, detail } => {
                write!(f, "type error in {} at command {}: {}", op, at, detail)
            }
            CompiledEvalError::DivisionByZero { at } => {
                write!(f, "division by zero at command {}", at)
            }
            CompiledEvalError::StepLimitExceeded { limit } => {
                write!(f, "step limit {} exceeded", limit)
            }
            CompiledEvalError::RecursionLimitExceeded { limit } => {
                write!(f, "recursion limit {} exceeded", limit)
            }
            CompiledEvalError::FellOffEnd { at } => {
                write!(f, "execution fell off the command stream at {}", at)
            }
            CompiledEvalError::Host { at, message } => {
                write!(f, "host error at command {}: {}", at, message)
            }
            CompiledEvalError::UnsupportedTarget { at, op } => {
                write!(f, "unsupported assignment/access target for {} at command {}", op, at)
            }
        }
    }
}

impl std::error::Error for CompiledEvalError {}

/// Host callbacks for values/operations the minimal VM cannot model directly.
///
/// Returning `Err` aborts evaluation with `CompiledEvalError::Host`.
pub trait CompiledHost {
    fn get_global(&mut self, _name: &str) -> Option<CompiledValue> {
        None
    }
    fn call_function(&mut self, name: &str, _args: &[CompiledValue]) -> Result<CompiledValue, String> {
        Err(format!("external function `{}` is not supported by host", name))
    }
    fn call_method(
        &mut self,
        _target: &CompiledValue,
        name: &str,
        _args: &[CompiledValue],
    ) -> Result<CompiledValue, String> {
        Err(format!("method `{}` is not supported by host", name))
    }
    fn get_property(&mut self, _target: &CompiledValue, name: &str) -> Result<CompiledValue, String> {
        Err(format!("property read `{}` is not supported by host", name))
    }
    fn set_property(
        &mut self,
        _target: &CompiledValue,
        name: &str,
        _value: CompiledValue,
    ) -> Result<(), String> {
        Err(format!("property write `{}` is not supported by host", name))
    }
    fn get_index(
        &mut self,
        _target: &CompiledValue,
        _index: &CompiledValue,
    ) -> Result<CompiledValue, String> {
        Err("index read is not supported by host".to_string())
    }
    fn set_index(
        &mut self,
        _target: &CompiledValue,
        _index: &CompiledValue,
        _value: CompiledValue,
    ) -> Result<(), String> {
        Err("index write is not supported by host".to_string())
    }
    fn construct(&mut self, name: &str, _args: &[CompiledValue]) -> Result<CompiledValue, String> {
        Err(format!("constructor `{}` is not supported by host", name))
    }
    fn iterate(&mut self, _value: &CompiledValue) -> Result<Vec<CompiledValue>, String> {
        Err("iteration is not supported by host".to_string())
    }
}

/// Minimal stack-VM evaluator for compiled modules.
///
/// Supported subset: constants, locals/globals, assignment, arithmetic/comparison/logic,
/// jumps, local calls, temps, try/raise, basic property/index access and host-backed
/// calls/construction. Unsupported operations return explicit errors.
pub struct CompiledVm<'a> {
    module: &'a CompiledModule,
    globals: Vec<CompiledValue>,
    steps: usize,
    step_limit: usize,
    max_depth: usize,
    host: Option<&'a mut dyn CompiledHost>,
    iterators: Vec<IteratorState>,
    /// Last raised exception description, consumed by `ОписаниеОшибки` (106).
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
struct IteratorState {
    items: Vec<CompiledValue>,
    index: usize,
}

#[derive(Debug, Clone)]
enum StackItem {
    Value(CompiledValue),
    Local(usize),
    Global(usize),
    /// Reference to a VM temp slot (target for `Assign`, value when read).
    Temp(usize),
    /// Property target for read/assign: (target, prop_name).
    Property(CompiledValue, String),
    /// Index target for read/assign: (target, index).
    Index(CompiledValue, CompiledValue),
}

#[derive(Debug, Clone)]
struct TryHandler {
    catch_ip: usize,
    stack_len: usize,
}

struct Frame {
    locals: Vec<CompiledValue>,
    result: CompiledValue,
    last_return: CompiledValue,
    pending_args: Option<usize>,
    temps: Vec<CompiledValue>,
    try_handlers: Vec<TryHandler>,
}

impl<'a> CompiledVm<'a> {
    pub fn new(module: &'a CompiledModule) -> Self {
        CompiledVm {
            module,
            globals: vec![CompiledValue::Undefined; module.vars.len()],
            steps: 0,
            step_limit: 1_000_000,
            max_depth: 8,
            host: None,
            iterators: Vec::new(),
            last_error: None,
        }
    }

    pub fn with_step_limit(module: &'a CompiledModule, step_limit: usize) -> Self {
        let mut vm = Self::new(module);
        vm.step_limit = step_limit.max(1);
        vm
    }

    pub fn with_host(module: &'a CompiledModule, host: &'a mut dyn CompiledHost) -> Self {
        let mut vm = Self::new(module);
        vm.host = Some(host);
        vm
    }

    pub fn globals(&self) -> &[CompiledValue] {
        &self.globals
    }

    pub fn globals_mut(&mut self) -> &mut [CompiledValue] {
        &mut self.globals
    }

    pub fn call(
        &mut self,
        name: &str,
        args: &[CompiledValue],
    ) -> Result<CompiledValue, CompiledEvalError> {
        let proc_index = self.module.procedure_index(name).ok_or_else(|| {
            CompiledEvalError::UnknownProcedure {
                name: name.to_string(),
            }
        })?;
        self.run_proc(proc_index, args, 0)
    }

    fn run_proc(
        &mut self,
        proc_index: usize,
        args: &[CompiledValue],
        depth: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        if depth > self.max_depth {
            return Err(CompiledEvalError::RecursionLimitExceeded {
                limit: self.max_depth,
            });
        }
        let proc = self
            .module
            .procs
            .get(proc_index)
            .ok_or(CompiledEvalError::BadProcedureIndex {
                at: 0,
                index: proc_index as i64,
            })?;
        if proc.is_external() {
            return Err(CompiledEvalError::UnsupportedRoutine {
                name: proc.name.clone(),
            });
        }
        if args.len() > proc.param_count {
            return Err(CompiledEvalError::Arity {
                name: proc.name.clone(),
                expected: proc.param_count,
                got: args.len(),
            });
        }
        let slots = proc.parameter_slots();
        let mut locals = vec![CompiledValue::Undefined; proc.locals.len().max(proc.param_count)];
        for (param_index, slot) in slots.iter().enumerate() {
            if param_index >= proc.param_count {
                break;
            }
            if let Some(arg) = args.get(param_index) {
                locals[*slot] = arg.clone();
            } else if let Some(default) = proc.defaults.get(param_index) {
                if !matches!(default, CompiledConst::NoValue) {
                    locals[*slot] = CompiledValue::from_const(default)?;
                } else {
                    return Err(CompiledEvalError::Arity {
                        name: proc.name.clone(),
                        expected: proc.param_count,
                        got: args.len(),
                    });
                }
            } else {
                return Err(CompiledEvalError::Arity {
                    name: proc.name.clone(),
                    expected: proc.param_count,
                    got: args.len(),
                });
            }
        }
        let start = proc.entry as usize;
        let commands = &self.module.commands;
        if start >= commands.len() {
            return Err(CompiledEvalError::BadJumpTarget {
                at: start,
                target: start as i64,
                len: commands.len(),
            });
        }
        let mut frame = Frame {
            locals,
            result: CompiledValue::Undefined,
            last_return: CompiledValue::Undefined,
            pending_args: None,
            temps: Vec::new(),
            try_handlers: Vec::new(),
        };
        let mut stack: Vec<StackItem> = Vec::new();
        let mut ip = start;
        while ip < commands.len() {
            self.steps += 1;
            if self.steps > self.step_limit {
                return Err(CompiledEvalError::StepLimitExceeded {
                    limit: self.step_limit,
                });
            }
            let cmd = commands[ip];
            let op = cmd.opcode;
            let arg = cmd.arg;
            match op {
                0 => { /* Nop */ }
                1 => { /* LineNum */ }
                2 => {
                    if arg < 0 || arg as usize >= self.globals.len() {
                        return Err(CompiledEvalError::BadGlobalIndex { at: ip, index: arg });
                    }
                    stack.push(StackItem::Global(arg as usize));
                }
                3 => {
                    if arg < 0 || arg as usize >= frame.locals.len() {
                        return Err(CompiledEvalError::BadLocalIndex { at: ip, index: arg });
                    }
                    stack.push(StackItem::Local(arg as usize));
                }
                4 => {
                    let c = if arg < 0 { None } else { self.module.consts.get(arg as usize) };
                    let c = c.ok_or(CompiledEvalError::BadConstIndex { at: ip, index: arg })?;
                    stack.push(StackItem::Value(CompiledValue::from_const(c)?));
                }
                5 => stack.push(StackItem::Value(frame.last_return.clone())),
                6 => stack.push(StackItem::Value(CompiledValue::Bool(false))),
                7 => stack.push(StackItem::Value(CompiledValue::Bool(true))),
                8 => stack.push(StackItem::Value(CompiledValue::Undefined)),
                9 => stack.push(StackItem::Value(CompiledValue::Null)),
                10 => stack.push(StackItem::Value(CompiledValue::Empty)),
                12 => {
                    let name = self.const_string(arg).ok_or(CompiledEvalError::BadConstIndex { at: ip, index: arg })?.to_string();
                    let target = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Property(target, name));
                }
                13 => {
                    let index = self.pop_value(&mut stack, &frame, ip)?;
                    let target = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Index(target, index));
                }
                14 => {
                    // Iter: pop collection, create a VM-owned iterator handle.
                    let coll = self.pop_value(&mut stack, &frame, ip)?;
                    let items = if let Some(host) = self.host.as_deref_mut() {
                        host.iterate(&coll).map_err(|message| CompiledEvalError::Host { at: ip, message })?
                    } else {
                        match coll {
                            CompiledValue::Array(items) => items,
                            _ => return Err(CompiledEvalError::Host { at: ip, message: "iteration requires host or Array value".to_string() }),
                        }
                    };
                    self.iterators.push(IteratorState { items, index: 0 });
                    let id = self.iterators.len() as u64;
                    stack.push(StackItem::Value(CompiledValue::Iterator(id)));
                }
                15 => {
                    if arg == 0 {
                        // Real 1C compiler loop: `LdLoc elemVar; Next 0; JmpFalse end`.
                        // The variable holds the iterator handle (copied from a temp);
                        // Next advances it, stores the next element back into the
                        // variable and pushes a Boolean result.
                        let target_item = pop_item(&mut stack, ip)?;
                        let it_val = match &target_item {
                            StackItem::Local(s) => frame.locals[*s].clone(),
                            StackItem::Global(s) => self.globals[*s].clone(),
                            StackItem::Temp(t) => frame.temps.get(*t).cloned().unwrap_or(CompiledValue::Undefined),
                            StackItem::Value(v) => v.clone(),
                            _ => return Err(CompiledEvalError::UnsupportedTarget { at: ip, op: "Next" }),
                        };
                        let next = match it_val {
                            CompiledValue::Iterator(id) => {
                                let idx = (id as usize).saturating_sub(1);
                                let state = self.iterators.get_mut(idx).ok_or_else(|| CompiledEvalError::Host {
                                    at: ip,
                                    message: format!("unknown iterator handle {}", id),
                                })?;
                                if state.index < state.items.len() {
                                    let v = state.items[state.index].clone();
                                    state.index += 1;
                                    Some(v)
                                } else {
                                    None
                                }
                            }
                            _ => return Err(CompiledEvalError::TypeError {
                                at: ip,
                                op: "Next",
                                detail: format!("expected iterator, got {:?}", it_val),
                            }),
                        };
                        if let Some(value) = next {
                            match target_item {
                                StackItem::Local(slot) => frame.locals[slot] = value,
                                StackItem::Global(slot) => self.globals[slot] = value,
                                StackItem::Temp(t) => {
                                    if frame.temps.len() <= t { frame.temps.resize(t + 1, CompiledValue::Undefined); }
                                    frame.temps[t] = value;
                                }
                                _ => return Err(CompiledEvalError::InvalidAssignTarget { at: ip }),
                            }
                            stack.push(StackItem::Value(CompiledValue::Bool(true)));
                        } else {
                            stack.push(StackItem::Value(CompiledValue::Bool(false)));
                        }
                    } else {
                        // Synthetic single-op form: [.., iter, var_ref]; jump to arg on end.
                        let a = pop_item(&mut stack, ip)?;
                        let b = pop_item(&mut stack, ip)?;
                        let (var_item, it_item) = match (&a, &b) {
                            (StackItem::Local(_) | StackItem::Global(_), StackItem::Value(CompiledValue::Iterator(_))) => (a, b),
                            (StackItem::Value(CompiledValue::Iterator(_)), StackItem::Local(_) | StackItem::Global(_)) => (b, a),
                            (StackItem::Local(_) | StackItem::Global(_), StackItem::Value(CompiledValue::Array(_))) => (a, b),
                            (StackItem::Value(CompiledValue::Array(_)), StackItem::Local(_) | StackItem::Global(_)) => (b, a),
                            _ => (a, b),
                        };
                        let mut it_val = match it_item {
                            StackItem::Value(v) => v,
                            StackItem::Local(s) => frame.locals[s].clone(),
                            StackItem::Global(s) => self.globals[s].clone(),
                            _ => return Err(CompiledEvalError::UnsupportedTarget { at: ip, op: "Next(iter)" }),
                        };
                        let next_item = match &mut it_val {
                            CompiledValue::Iterator(id) => {
                                let idx = (*id as usize).saturating_sub(1);
                                let state = self.iterators.get_mut(idx).ok_or_else(|| CompiledEvalError::Host {
                                    at: ip,
                                    message: format!("unknown iterator handle {}", id),
                                })?;
                                if state.index < state.items.len() {
                                    let v = state.items[state.index].clone();
                                    state.index += 1;
                                    Some(v)
                                } else {
                                    None
                                }
                            }
                            CompiledValue::Array(items) if !items.is_empty() => {
                                let idx = match items[0] {
                                    CompiledValue::Number(n) => n as usize,
                                    _ => 0,
                                };
                                let data_len = items.len().saturating_sub(1);
                                if idx < data_len {
                                    let value = items[idx + 1].clone();
                                    items[0] = CompiledValue::Number((idx + 1) as f64);
                                    Some(value)
                                } else {
                                    None
                                }
                            }
                            _ => return Err(CompiledEvalError::UnsupportedTarget { at: ip, op: "Next" }),
                        };
                        if let Some(value) = next_item {
                            match var_item {
                                StackItem::Local(slot) => frame.locals[slot] = value,
                                StackItem::Global(slot) => self.globals[slot] = value,
                                _ => return Err(CompiledEvalError::InvalidAssignTarget { at: ip }),
                            }
                            stack.push(StackItem::Value(it_val));
                        } else {
                            ip = check_jump(ip, arg, commands.len())?;
                            continue;
                        }
                    }
                }
                16 => {
                    let rhs = self.pop_value(&mut stack, &frame, ip)?;
                    let target = stack.pop().ok_or(CompiledEvalError::StackUnderflow { at: ip, need: 2, have: 1 })?;
                    match target {
                        StackItem::Local(slot) => frame.locals[slot] = rhs,
                        StackItem::Global(slot) => self.globals[slot] = rhs,
                        StackItem::Temp(t) => {
                            if frame.temps.len() <= t { frame.temps.resize(t + 1, CompiledValue::Undefined); }
                            frame.temps[t] = rhs;
                        }
                        StackItem::Property(obj, name) => {
                            let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: "property assignment requires host".to_string() })?;
                            host.set_property(&obj, &name, rhs).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                        }
                        StackItem::Index(obj, index) => {
                            let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: "index assignment requires host".to_string() })?;
                            host.set_index(&obj, &index, rhs).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                        }
                        StackItem::Value(_) => {
                            return Err(CompiledEvalError::InvalidAssignTarget { at: ip });
                        }
                    }
                }
                17 => {
                    frame.result = self.pop_value(&mut stack, &frame, ip)?;
                }
                18 => {
                    if arg < 0 {
                        return Err(CompiledEvalError::TypeError { at: ip, op: "ArgNum", detail: format!("negative argument count {}", arg) });
                    }
                    frame.pending_args = Some(arg as usize);
                }
                19 => {
                    let n = frame.pending_args.take().ok_or(CompiledEvalError::MissingArgNum { at: ip })?;
                    let mut call_args = Vec::with_capacity(n);
                    for _ in 0..n {
                        call_args.push(self.pop_value(&mut stack, &frame, ip)?);
                    }
                    call_args.reverse();
                    if arg < 0 || arg as usize >= self.module.procs.len() {
                        return Err(CompiledEvalError::BadProcedureIndex { at: ip, index: arg });
                    }
                    let target = &self.module.procs[arg as usize];
                    if target.is_external() {
                        // External proc: delegate to host by name as function.
                        let name = target.name.clone();
                        let host = self.host.as_deref_mut().ok_or(CompiledEvalError::UnsupportedRoutine { name: name.clone() })?;
                        let result = host.call_function(&name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                        frame.last_return = result;
                    } else {
                        let result = self.run_proc(arg as usize, &call_args, depth + 1)?;
                        frame.last_return = result;
                    }
                }
                20 | 21 => {
                    let name = self.const_string(arg).ok_or(CompiledEvalError::BadConstIndex { at: ip, index: arg })?.to_string();
                    let n = frame.pending_args.take().ok_or(CompiledEvalError::MissingArgNum { at: ip })?;
                    let mut call_args = Vec::with_capacity(n);
                    for _ in 0..n {
                        call_args.push(self.pop_value(&mut stack, &frame, ip)?);
                    }
                    call_args.reverse();

                    // Method call pattern: receiver is a Property(target, propName) left on stack.
                    if let Some(StackItem::Property(_, prop_name)) = stack.last().cloned() {
                        if prop_name.eq_ignore_ascii_case(&name) {
                            // obj.Method() where LdProp loaded the method name.
                            if let Some(StackItem::Property(target, _)) = stack.pop() {
                                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: format!("method call `{}` requires host", name) })?;
                                let result = host.call_method(&target, &name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                                frame.last_return = result;
                                ip += 1;
                                continue;
                            }
                        } else {
                            // obj.prop.Method(): resolve prop to value, then call method on it.
                            if let Some(StackItem::Property(target, prop)) = stack.pop() {
                                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: format!("method call `{}` requires host", name) })?;
                                let receiver = host.get_property(&target, &prop).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                                let result = host.call_method(&receiver, &name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                                frame.last_return = result;
                                ip += 1;
                                continue;
                            }
                        }
                    }

                    // Value-receiver method call pattern (receiver pushed as value, not Property).
                    if matches!(stack.last(), Some(StackItem::Value(_))) {
                        let receiver = self.pop_value(&mut stack, &frame, ip)?;
                        let method_res = {
                            let host = self.host.as_deref_mut();
                            match host {
                                Some(host) => Some(host.call_method(&receiver, &name, &call_args)),
                                None => None,
                            }
                        };
                        if let Some(res) = method_res {
                            match res {
                                Ok(result) => {
                                    frame.last_return = result;
                                    ip += 1;
                                    continue;
                                }
                                Err(message) => {
                                    // Generic host default means "I don't know this method";
                                    // restore receiver and fall through to function resolution.
                                    if message.ends_with("is not supported by host") {
                                        stack.push(StackItem::Value(receiver));
                                    } else {
                                        // Real method-call attempt failed.
                                        stack.push(StackItem::Value(receiver));
                                        return Err(CompiledEvalError::Host { at: ip, message });
                                    }
                                }
                            }
                        } else {
                            stack.push(StackItem::Value(receiver));
                        }
                    }

                    // Index expression as receiver: `Collection[key].Method(args)`
                    // compiles to `<target>; <index>; LdIndex; <args>; ArgNum n; CallFunc Method`.
                    if matches!(stack.last(), Some(StackItem::Index(_, _))) {
                        let receiver = self.pop_value(&mut stack, &frame, ip)?;
                        let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: format!("method call `{}` requires host", name) })?;
                        let result = host.call_method(&receiver, &name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                        frame.last_return = result;
                        ip += 1;
                        continue;
                    }

                    // Receiver held in a local/global variable: `Var.Method(args)`
                    // compiles to `LdLoc/LdVar Var; <args>; ArgNum n; CallFunc Method`.
                    // If the top of stack is still a variable slot, treat it as the
                    // method receiver first and fall back to function resolution when
                    // the value does not implement a method with that name.
                    if matches!(
                        stack.last(),
                        Some(StackItem::Local(_)) | Some(StackItem::Global(_)) | Some(StackItem::Temp(_))
                    ) {
                        // A global receiver is typically a common module or a
                        // platform object (`Модуль.Метод(...)`, `Метаданные.*`).
                        // If the method call fails, never fall back to a local
                        // procedure with the same name: exported wrappers in
                        // compiled modules delegate to another module's method
                        // of the same name, so a fallback would recurse forever
                        // and hide the real error.
                        let receiver_is_global = matches!(stack.last(), Some(StackItem::Global(_)));
                        let receiver = self.pop_value(&mut stack, &frame, ip)?;
                        let call = match self.host.as_deref_mut() {
                            Some(host) => Some(host.call_method(&receiver, &name, &call_args)),
                            None => None,
                        };
                        match call {
                            Some(Ok(result)) => {
                                frame.last_return = result;
                                ip += 1;
                                continue;
                            }
                            Some(Err(message))
                                if !receiver_is_global
                                    && (message.contains("не поддерживается")
                                        || message.contains("is not supported by host")) =>
                            {
                                stack.push(StackItem::Value(receiver));
                            }
                            Some(Err(message)) => {
                                return Err(CompiledEvalError::Host { at: ip, message });
                            }
                            None => {
                                stack.push(StackItem::Value(receiver));
                            }
                        }
                    }

                    // Local module routine by name?
                    if let Some(proc_idx) = self.module.procedure_index(&name) {
                        let target = &self.module.procs[proc_idx];
                        if target.is_external() {
                            let host = self.host.as_deref_mut().ok_or(CompiledEvalError::UnsupportedRoutine { name: name.clone() })?;
                            let result = host.call_function(&name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                            frame.last_return = result;
                        } else {
                            let result = self.run_proc(proc_idx, &call_args, depth + 1)?;
                            frame.last_return = result;
                        }
                    } else {
                        let host = self.host.as_deref_mut().ok_or(CompiledEvalError::UnsupportedMethod { method: name.clone() })?;
                        let result = host.call_function(&name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                        frame.last_return = result;
                    }
                }
                22 => {
                    return Ok(frame.result);
                }
                23 => {
                    let value = self.pop_value(&mut stack, &frame, ip)?;
                    let n = expect_number(&value, ip, "Minus")?;
                    stack.push(StackItem::Value(CompiledValue::Number(-n)));
                }
                24 | 25 | 26 | 27 | 28 => {
                    let rhs = self.pop_value(&mut stack, &frame, ip)?;
                    let lhs = self.pop_value(&mut stack, &frame, ip)?;
                    let value = eval_arith(op, lhs, rhs, ip)?;
                    stack.push(StackItem::Value(value));
                }
                29 => {
                    let value = self.pop_value(&mut stack, &frame, ip)?;
                    let b = expect_bool(&value, ip, "Not")?;
                    stack.push(StackItem::Value(CompiledValue::Bool(!b)));
                }
                30 | 31 => {
                    let target = check_jump(ip, arg, commands.len())?;
                    let value = self.pop_value(&mut stack, &frame, ip)?;
                    let b = expect_bool(&value, ip, if op == 30 { "And" } else { "Or" })?;
                    let jump = if op == 30 { !b } else { b };
                    if jump {
                        stack.push(StackItem::Value(CompiledValue::Bool(b)));
                        ip = target;
                        continue;
                    }
                }
                33..=38 => {
                    let rhs = self.pop_value(&mut stack, &frame, ip)?;
                    let lhs = self.pop_value(&mut stack, &frame, ip)?;
                    let result = eval_compare(op, &lhs, &rhs, ip)?;
                    stack.push(StackItem::Value(CompiledValue::Bool(result)));
                }
                39 => {
                    ip = check_jump(ip, arg, commands.len())?;
                    continue;
                }
                40 | 41 => {
                    let target = check_jump(ip, arg, commands.len())?;
                    let value = self.pop_value(&mut stack, &frame, ip)?;
                    let b = expect_bool(&value, ip, if op == 40 { "JmpFalse" } else { "JmpTrue" })?;
                    let jump = if op == 40 { !b } else { b };
                    if jump {
                        ip = target;
                        continue;
                    }
                }
                42 => {
                    // Goto: unconditional jump.
                    ip = check_jump(ip, arg, commands.len())?;
                    continue;
                }
                43 => {
                    // Inc: mutating increment of a variable target.
                    // Real bytecode mutates target and does not push a value.
                    let target = stack.pop().ok_or(CompiledEvalError::StackUnderflow { at: ip, need: 1, have: 0 })?;
                    let delta = if arg == 0 { 1.0 } else { arg as f64 };
                    match target {
                        StackItem::Local(slot) => {
                            let n = expect_number(&frame.locals[slot], ip, "Inc")?;
                            frame.locals[slot] = CompiledValue::Number(n + delta);
                        }
                        StackItem::Global(slot) => {
                            let n = expect_number(&self.globals[slot], ip, "Inc")?;
                            self.globals[slot] = CompiledValue::Number(n + delta);
                        }
                        _ => return Err(CompiledEvalError::UnsupportedTarget { at: ip, op: "Inc" }),
                    }
                }
                44 => {
                    // BeginTry: arg is catch handler address.
                    let catch_ip = check_jump(ip, arg, commands.len())?;
                    frame.try_handlers.push(TryHandler { catch_ip, stack_len: stack.len() });
                }
                45 => {
                    // BlckEnd(N): N==0 means end block/return current result (legacy behavior).
                    // N>0 unwinds N try handlers.
                    if arg == 0 {
                        return Ok(frame.result);
                    }
                    let n = arg as usize;
                    for _ in 0..n {
                        if frame.try_handlers.pop().is_none() {
                            return Err(CompiledEvalError::UnsupportedOpcode { opcode: op, mnemonic: format!("BlckEnd({})", arg), at: ip });
                        }
                    }
                }
                46 => {
                    // EndTry: normal completion of try block - pop handler.
                    if frame.try_handlers.pop().is_none() {
                        return Err(CompiledEvalError::UnsupportedOpcode { opcode: op, mnemonic: "EndTry".to_string(), at: ip });
                    }
                }
                47 => {
                    // Raise: unwind to nearest try handler.
                    let exc = if stack.is_empty() {
                        CompiledValue::Undefined
                    } else {
                        self.pop_value(&mut stack, &frame, ip).unwrap_or(CompiledValue::Undefined)
                    };
                    if !matches!(exc, CompiledValue::Undefined) {
                        self.last_error = Some(exc.display_1c());
                    }
                    if let Some(h) = frame.try_handlers.pop() {
                        stack.truncate(h.stack_len);
                        // Exception value is not modeled; push Undefined as placeholder.
                        stack.push(StackItem::Value(CompiledValue::Undefined));
                        ip = h.catch_ip;
                        continue;
                    }
                    return Err(CompiledEvalError::Host { at: ip, message: "unhandled exception (Raise)".to_string() });
                }
                48 => {
                    // PutTmp: initialize a temp slot. Real compiler emits it with an
                    // empty stack before a `foreach` loop; synthetic callers may have
                    // the initial value on the stack.
                    let idx = arg.max(0) as usize;
                    if frame.temps.len() <= idx {
                        frame.temps.resize(idx + 1, CompiledValue::Undefined);
                    }
                    if !stack.is_empty() {
                        let v = self.peek_value(&stack, &frame, ip)?;
                        frame.temps[idx] = v;
                    }
                }
                49 => {
                    // LdTmp: push a reference to temp slot arg (valid target and value).
                    let idx = arg.max(0) as usize;
                    if frame.temps.len() <= idx {
                        frame.temps.resize(idx + 1, CompiledValue::Undefined);
                    }
                    stack.push(StackItem::Temp(idx));
                }
                50 => {
                    // PopTmp: operand is the number of temp variables to pop;
                    // PopTmp 0 is a no-op (values still referenced on the stack
                    // must remain resolvable).
                    if arg > 0 {
                        let n = arg as usize;
                        let new_len = frame.temps.len().saturating_sub(n);
                        frame.temps.truncate(new_len);
                    }
                }
                51 => {
                    // New: construct by name from const pool.
                    let name = self.const_string(arg).ok_or(CompiledEvalError::BadConstIndex { at: ip, index: arg })?.to_string();
                    let n = frame.pending_args.take().unwrap_or(0);
                    let mut call_args = Vec::with_capacity(n);
                    for _ in 0..n {
                        call_args.push(self.pop_value(&mut stack, &frame, ip)?);
                    }
                    call_args.reverse();
                    let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: format!("constructor `{}` requires host", name) })?;
                    let obj = host.construct(&name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                    stack.push(StackItem::Value(obj));
                }
                111 => {
                    // Новый <dynamic type name>: compiler layout for
                    // `Новый <expr>()` without arguments is
                    // `<lvalue target>; <type name>; LdUndef; Новый 0`.
                    let top = self.pop_value(&mut stack, &frame, ip)?;
                    let (type_name, call_args) = match &top {
                        CompiledValue::Undefined => {
                            let type_value = self.pop_value(&mut stack, &frame, ip)?;
                            let name = match type_value {
                                CompiledValue::String(s) => s,
                                other => other.display_1c(),
                            };
                            (name, Vec::new())
                        }
                        CompiledValue::String(s) => (s.clone(), Vec::new()),
                        other => (other.display_1c(), Vec::new()),
                    };
                    let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host { at: ip, message: format!("constructor `{}` requires host", type_name) })?;
                    let obj = host.construct(&type_name, &call_args).map_err(|message| CompiledEvalError::Host { at: ip, message })?;
                    stack.push(StackItem::Value(obj));
                }
                53 => {
                    // СтрДлина (string length)
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.as_str(), _ => return Err(CompiledEvalError::TypeError { at: ip, op: "СтрДлина", detail: format!("expected String, got {:?}", v) }) };
                    stack.push(StackItem::Value(CompiledValue::Number(s.chars().count() as f64)));
                }
                54 | 55 | 56 => {
                    // СокрЛП/СокрЛ/СокрП
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.clone(), _ => return Err(CompiledEvalError::TypeError { at: ip, op: "Trim", detail: format!("expected String, got {:?}", v) }) };
                    let r = match op { 54 => s.trim().to_string(), 55 => s.trim_start().to_string(), _ => s.trim_end().to_string() };
                    stack.push(StackItem::Value(CompiledValue::String(r)));
                }
                61 => {
                    // ВРег
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.clone(), _ => return Err(CompiledEvalError::TypeError { at: ip, op: "ВРег", detail: format!("expected String, got {:?}", v) }) };
                    stack.push(StackItem::Value(CompiledValue::String(s.to_uppercase())));
                }
                62 => {
                    // НРег
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.clone(), _ => return Err(CompiledEvalError::TypeError { at: ip, op: "НРег", detail: format!("expected String, got {:?}", v) }) };
                    stack.push(StackItem::Value(CompiledValue::String(s.to_lowercase())));
                }
                65 => {
                    // ПустаяСтрока
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let is_empty = match &v {
                        CompiledValue::String(s) => s.is_empty(),
                        CompiledValue::Undefined | CompiledValue::Null | CompiledValue::Empty => true,
                        _ => false,
                    };
                    stack.push(StackItem::Value(CompiledValue::Bool(is_empty)));
                }
                66 => {
                    // Цел
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let n = expect_number(&v, ip, "Цел")?;
                    stack.push(StackItem::Value(CompiledValue::Number(n.trunc())));
                }
                70 => {
                    // Число
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let n = match &v {
                        CompiledValue::Number(n) => *n,
                        CompiledValue::String(s) => s.trim().replace(',', ".").parse::<f64>().map_err(|_| CompiledEvalError::TypeError { at: ip, op: "Число", detail: format!("cannot parse number from {:?}", s) })?,
                        CompiledValue::Bool(b) => if *b { 1.0 } else { 0.0 },
                        _ => return Err(CompiledEvalError::TypeError { at: ip, op: "Число", detail: format!("cannot convert {:?}", v) }),
                    };
                    stack.push(StackItem::Value(CompiledValue::Number(n)));
                }
                71 => {
                    // Строка
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Value(CompiledValue::String(v.display_1c())));
                }
                69 => {
                    // Булево
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let b = match &v {
                        CompiledValue::Bool(b) => *b,
                        CompiledValue::Number(n) => *n != 0.0,
                        CompiledValue::String(s) => {
                            let t = s.trim().to_lowercase();
                            matches!(t.as_str(), "true" | "истина" | "да" | "1")
                        }
                        _ => false,
                    };
                    stack.push(StackItem::Value(CompiledValue::Bool(b)));
                }
                72 => {
                    // Дата(строка)
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    stack.push(StackItem::Value(CompiledValue::String(s)));
                }
                73 => {
                    // Дата(год, месяц, день)
                    let d = self.pop_value(&mut stack, &frame, ip)?;
                    let m = self.pop_value(&mut stack, &frame, ip)?;
                    let y = self.pop_value(&mut stack, &frame, ip)?;
                    let (yy,mm,dd) = (expect_number(&y,ip,"Дата")? as i64, expect_number(&m,ip,"Дата")? as i64, expect_number(&d,ip,"Дата")? as i64);
                    stack.push(StackItem::Value(CompiledValue::String(format!("{:04}{:02}{:02}000000", yy, mm, dd))));
                }
                74 => {
                    // Дата(год, месяц, день, час, мин, сек)
                    let sec = self.pop_value(&mut stack, &frame, ip)?;
                    let min = self.pop_value(&mut stack, &frame, ip)?;
                    let hour = self.pop_value(&mut stack, &frame, ip)?;
                    let d = self.pop_value(&mut stack, &frame, ip)?;
                    let m = self.pop_value(&mut stack, &frame, ip)?;
                    let y = self.pop_value(&mut stack, &frame, ip)?;
                    let (yy,mm,dd,hh,mi,ss) = (expect_number(&y,ip,"Дата")? as i64, expect_number(&m,ip,"Дата")? as i64, expect_number(&d,ip,"Дата")? as i64, expect_number(&hour,ip,"Дата")? as i64, expect_number(&min,ip,"Дата")? as i64, expect_number(&sec,ip,"Дата")? as i64);
                    stack.push(StackItem::Value(CompiledValue::String(format!("{:04}{:02}{:02}{:02}{:02}{:02}", yy, mm, dd, hh, mi, ss))));
                }
                75 => {
                    // ДобавитьМесяц(Дата, ЧислоМесяцев) - minimal passthrough
                    let _n = self.pop_value(&mut stack, &frame, ip)?;
                    let dt = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Value(dt));
                }
                99 => {
                    // ТекущаяДата()
                    stack.push(StackItem::Value(CompiledValue::String("00010101000000".to_string())));
                }
                82 | 83 | 84 | 85 | 86 | 87 => {
                    // Год/Месяц/День/Час/Минута/Секунда - minimal: only for Date(i64) not modeled; return 0 for unknown
                    let _v = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Value(CompiledValue::Number(0.0)));
                }
                57 | 58 => {
                    // Лев / Прав
                    let n = self.pop_value(&mut stack, &frame, ip)?;
                    let s = self.pop_value(&mut stack, &frame, ip)?;
                    let count = expect_number(&n, ip, "Лев/Прав")?.max(0.0) as usize;
                    let text = match &s { CompiledValue::String(st) => st.clone(), other => other.display_1c() };
                    let chars: Vec<char> = text.chars().collect();
                    let out: String = if op == 57 {
                        chars.into_iter().take(count).collect()
                    } else {
                        let skip = chars.len().saturating_sub(count);
                        chars.into_iter().skip(skip).collect()
                    };
                    stack.push(StackItem::Value(CompiledValue::String(out)));
                }
                59 => {
                    // Сред(Строка, Начало, Длина)
                    let len_v = self.pop_value(&mut stack, &frame, ip)?;
                    let start_v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = self.pop_value(&mut stack, &frame, ip)?;
                    let start = (expect_number(&start_v, ip, "Сред")? as isize - 1).max(0) as usize;
                    let len = expect_number(&len_v, ip, "Сред")?.max(0.0) as usize;
                    let text = match &s { CompiledValue::String(st) => st.clone(), other => other.display_1c() };
                    let out: String = text.chars().skip(start).take(len).collect();
                    stack.push(StackItem::Value(CompiledValue::String(out)));
                }
                60 => {
                    // Найти(Строка, ПодстрокаПоиска)
                    let needle = self.pop_value(&mut stack, &frame, ip)?;
                    let hay = self.pop_value(&mut stack, &frame, ip)?;
                    let hay_s = match &hay { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let needle_s = match &needle { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let pos = if needle_s.is_empty() { 0usize } else {
                        hay_s.find(&needle_s).map(|b| hay_s[..b].chars().count() + 1).unwrap_or(0)
                    };
                    stack.push(StackItem::Value(CompiledValue::Number(pos as f64)));
                }
                64 => {
                    // КодСимвола(Строка, НомерСимвола?)
                    let maybe_n = if !stack.is_empty() { Some(self.pop_value(&mut stack, &frame, ip)?) } else { None };
                    let (s, n) = if let Some(v) = maybe_n {
                        // could be (string, n) or just (string) depending; try to detect
                        if matches!(v, CompiledValue::Number(_)) {
                            let s = self.pop_value(&mut stack, &frame, ip)?;
                            (s, expect_number(&v, ip, "КодСимвола")? as usize)
                        } else {
                            (v, 1usize)
                        }
                    } else {
                        (CompiledValue::String(String::new()), 1usize)
                    };
                    let text = match &s { CompiledValue::String(st) => st.clone(), other => other.display_1c() };
                    let code = text.chars().nth(n.saturating_sub(1)).map(|c| c as u32 as f64).unwrap_or(0.0);
                    stack.push(StackItem::Value(CompiledValue::Number(code)));
                }
                93 | 94 => {
                    // НачалоДня/КонецДня - passthrough for now
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    stack.push(StackItem::Value(v));
                }
                100 => {
                    // СтрЗаменить(Строка, ПодстрокаПоиска, ПодстрокаЗамены)
                    let repl = self.pop_value(&mut stack, &frame, ip)?;
                    let needle = self.pop_value(&mut stack, &frame, ip)?;
                    let hay = self.pop_value(&mut stack, &frame, ip)?;
                    let hay_s = match &hay { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let needle_s = match &needle { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let repl_s = match &repl { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let out = if needle_s.is_empty() { hay_s } else { hay_s.replace(&needle_s, &repl_s) };
                    stack.push(StackItem::Value(CompiledValue::String(out)));
                }
                101 => {
                    // СтрЧислоСтрок
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(st) => st.as_str(), _ => "" };
                    let n = if s.is_empty() { 1 } else { s.lines().count().max(1) };
                    stack.push(StackItem::Value(CompiledValue::Number(n as f64)));
                }
                102 => {
                    // СтрПолучитьСтроку(Строка, НомерСтроки)
                    let n = self.pop_value(&mut stack, &frame, ip)?;
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(st) => st.clone(), other => other.display_1c() };
                    let idx = (expect_number(&n, ip, "СтрПолучитьСтроку")? as isize - 1).max(0) as usize;
                    let line = s.lines().nth(idx).unwrap_or("").to_string();
                    stack.push(StackItem::Value(CompiledValue::String(line)));
                }
                105 => {
                    // СтрЧислоВхождений(Строка, ПодстрокаПоиска)
                    let needle = self.pop_value(&mut stack, &frame, ip)?;
                    let hay = self.pop_value(&mut stack, &frame, ip)?;
                    let hay_s = match &hay { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let needle_s = match &needle { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let count = if needle_s.is_empty() { 0 } else { hay_s.matches(&needle_s).count() };
                    stack.push(StackItem::Value(CompiledValue::Number(count as f64)));
                }
                103 | 104 => {
                    // Мин / Макс
                    let b = self.pop_value(&mut stack, &frame, ip)?;
                    let a = self.pop_value(&mut stack, &frame, ip)?;
                    let na = expect_number(&a, ip, "Мин/Макс")?;
                    let nb = expect_number(&b, ip, "Мин/Макс")?;
                    let r = if op == 103 { na.min(nb) } else { na.max(nb) };
                    stack.push(StackItem::Value(CompiledValue::Number(r)));
                }
                106 => {
                    // ОписаниеОшибки: only meaningful inside an exception handler,
                    // where the VM currently does not model the error object yet.
                    stack.push(StackItem::Value(CompiledValue::String(self.last_error.clone().unwrap_or_default())));
                }
                107 => {
                    // ТипЗнч
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let name = match &v {
                        CompiledValue::Undefined => "Неопределено",
                        CompiledValue::Null => "Null",
                        CompiledValue::Bool(_) => "Булево",
                        CompiledValue::Number(_) => "Число",
                        CompiledValue::String(_) => "Строка",
                        CompiledValue::Date(_) => "Дата",
                        CompiledValue::Empty => "Неопределено",
                        CompiledValue::Array(_) => "Массив",
                        CompiledValue::Iterator(_) => "Итератор",
                        CompiledValue::HostRef(_) => "Объект",
                    }.to_string();
                    stack.push(StackItem::Value(CompiledValue::String(name)));
                }
                108 => {
                    // Тип(name)
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let name = match v { CompiledValue::String(s) => s, other => other.display_1c() };
                    stack.push(StackItem::Value(CompiledValue::String(name)));
                }
                112 | 113 | 114 | 115 | 116 | 117 | 118 | 120 | 121 | 122 => {
                    // unary math
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let n = expect_number(&v, ip, "math")?;
                    let r = match op {
                        112 => n.acos(),
                        113 => n.asin(),
                        114 => n.atan(),
                        115 => n.cos(),
                        116 => n.exp(),
                        117 => n.ln(),
                        118 => n.log10(),
                        120 => n.sin(),
                        121 => n.sqrt(),
                        122 => n.tan(),
                        _ => n,
                    };
                    stack.push(StackItem::Value(CompiledValue::Number(r)));
                }
                119 => {
                    // Pow(base, exp)
                    let exp = self.pop_value(&mut stack, &frame, ip)?;
                    let base = self.pop_value(&mut stack, &frame, ip)?;
                    let r = expect_number(&base, ip, "Pow")?.powf(expect_number(&exp, ip, "Pow")?);
                    stack.push(StackItem::Value(CompiledValue::Number(r)));
                }
                127 => {
                    // ТРег (title case)
                    let v = self.pop_value(&mut stack, &frame, ip)?;
                    let s = match &v { CompiledValue::String(s) => s.clone(), other => other.display_1c() };
                    let mut out = String::new();
                    let mut upper = true;
                    for ch in s.chars() {
                        if upper { for u in ch.to_uppercase() { out.push(u); } upper = false; }
                        else { for l in ch.to_lowercase() { out.push(l); } }
                        if ch.is_whitespace() || ch == '-' { upper = true; }
                    }
                    stack.push(StackItem::Value(CompiledValue::String(out)));
                }
                _ => {
                    return Err(CompiledEvalError::UnsupportedOpcode {
                        opcode: op,
                        mnemonic: commands[ip].mnemonic(),
                        at: ip,
                    });
                }
            }
            ip += 1;
        }
        Err(CompiledEvalError::FellOffEnd { at: ip })
    }

    fn pop_value(
        &mut self,
        stack: &mut Vec<StackItem>,
        frame: &Frame,
        at: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        match pop_item(stack, at)? {
            StackItem::Value(v) => Ok(v),
            StackItem::Local(slot) => Ok(frame.locals[slot].clone()),
            StackItem::Temp(t) => Ok(frame.temps.get(t).cloned().unwrap_or(CompiledValue::Undefined)),
            StackItem::Global(slot) => {
                let v = self.globals[slot].clone();
                if matches!(v, CompiledValue::Undefined) {
                    if let Some(name) = self.module.vars.get(slot).map(|v| v.name.clone()) {
                        if let Some(host) = self.host.as_deref_mut() {
                            if let Some(gv) = host.get_global(&name) {
                                self.globals[slot] = gv.clone();
                                return Ok(gv);
                            }
                        }
                    }
                }
                Ok(v)
            }
            StackItem::Property(target, name) => {
                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host {
                    at,
                    message: format!("property read `{}` requires host", name),
                })?;
                host.get_property(&target, &name)
                    .map_err(|message| CompiledEvalError::Host { at, message })
            }
            StackItem::Index(target, index) => {
                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host {
                    at,
                    message: "index read requires host".to_string(),
                })?;
                host.get_index(&target, &index)
                    .map_err(|message| CompiledEvalError::Host { at, message })
            }
        }
    }

    fn peek_value(
        &mut self,
        stack: &[StackItem],
        frame: &Frame,
        at: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        let item = stack.last().cloned().ok_or(CompiledEvalError::StackUnderflow { at, need: 1, have: 0 })?;
        match item {
            StackItem::Value(v) => Ok(v),
            StackItem::Local(slot) => Ok(frame.locals[slot].clone()),
            StackItem::Temp(t) => Ok(frame.temps.get(t).cloned().unwrap_or(CompiledValue::Undefined)),
            StackItem::Global(slot) => {
                let v = self.globals[slot].clone();
                if matches!(v, CompiledValue::Undefined) {
                    if let Some(name) = self.module.vars.get(slot).map(|v| v.name.clone()) {
                        if let Some(host) = self.host.as_deref_mut() {
                            if let Some(gv) = host.get_global(&name) {
                                self.globals[slot] = gv.clone();
                                return Ok(gv);
                            }
                        }
                    }
                }
                Ok(v)
            }
            StackItem::Property(target, name) => {
                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host {
                    at,
                    message: format!("property read `{}` requires host", name),
                })?;
                host.get_property(&target, &name)
                    .map_err(|message| CompiledEvalError::Host { at, message })
            }
            StackItem::Index(target, index) => {
                let host = self.host.as_deref_mut().ok_or(CompiledEvalError::Host {
                    at,
                    message: "index read requires host".to_string(),
                })?;
                host.get_index(&target, &index)
                    .map_err(|message| CompiledEvalError::Host { at, message })
            }
        }
    }

    fn const_string(&self, index: i64) -> Option<&str> {
        if index < 0 {
            return None;
        }
        self.module.consts.get(index as usize)?.as_str()
    }
}

fn pop_item(stack: &mut Vec<StackItem>, at: usize) -> Result<StackItem, CompiledEvalError> {
    stack.pop().ok_or(CompiledEvalError::StackUnderflow {
        at,
        need: 1,
        have: 0,
    })
}

fn pop_value(
    stack: &mut Vec<StackItem>,
    frame: &Frame,
    globals: &[CompiledValue],
    at: usize,
) -> Result<CompiledValue, CompiledEvalError> {
    match pop_item(stack, at)? {
        StackItem::Value(v) => Ok(v),
        StackItem::Local(slot) => Ok(frame.locals[slot].clone()),
        StackItem::Temp(t) => Ok(frame.temps.get(t).cloned().unwrap_or(CompiledValue::Undefined)),
        StackItem::Global(slot) => Ok(globals[slot].clone()),
        StackItem::Property(_, name) => Err(CompiledEvalError::Host {
            at,
            message: format!("property read `{}` requires host", name),
        }),
        StackItem::Index(_, _) => Err(CompiledEvalError::Host {
            at,
            message: "index read requires host".to_string(),
        }),
    }
}

fn check_jump(at: usize, target: i64, len: usize) -> Result<usize, CompiledEvalError> {
    if target < 0 || target as usize >= len {
        return Err(CompiledEvalError::BadJumpTarget { at, target, len });
    }
    Ok(target as usize)
}

fn expect_bool(
    value: &CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<bool, CompiledEvalError> {
    match value {
        CompiledValue::Bool(b) => Ok(*b),
        other => Err(CompiledEvalError::TypeError {
            at,
            op,
            detail: format!("expected Boolean, got {:?}", other),
        }),
    }
}

fn expect_number(
    value: &CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<f64, CompiledEvalError> {
    match value {
        CompiledValue::Number(n) => Ok(*n),
        other => Err(CompiledEvalError::TypeError {
            at,
            op,
            detail: format!("expected Number, got {:?}", other),
        }),
    }
}

fn eval_arith(
    op: u32,
    lhs: CompiledValue,
    rhs: CompiledValue,
    at: usize,
) -> Result<CompiledValue, CompiledEvalError> {
    let name = match op {
        24 => "Add",
        25 => "Sub",
        26 => "Mul",
        27 => "Div",
        _ => "Mod",
    };
    if op == 24 && (matches!(lhs, CompiledValue::String(_)) || matches!(rhs, CompiledValue::String(_))) {
        return Ok(CompiledValue::String(format!(
            "{}{}",
            lhs.display_1c(),
            rhs.display_1c()
        )));
    }
    let a = expect_number(&lhs, at, name)?;
    let b = expect_number(&rhs, at, name)?;
    let result = match op {
        24 => a + b,
        25 => a - b,
        26 => a * b,
        27 => {
            if b == 0.0 {
                return Err(CompiledEvalError::DivisionByZero { at });
            }
            a / b
        }
        _ => {
            if b == 0.0 {
                return Err(CompiledEvalError::DivisionByZero { at });
            }
            a % b
        }
    };
    Ok(CompiledValue::Number(result))
}

fn eval_compare(
    op: u32,
    lhs: &CompiledValue,
    rhs: &CompiledValue,
    at: usize,
) -> Result<bool, CompiledEvalError> {
    let name = match op {
        33 => "Cmp",
        34 => "Ne",
        35 => "Gt",
        36 => "Lt",
        37 => "Gte",
        _ => "Lte",
    };
    let equal = match (lhs, rhs) {
        (CompiledValue::Number(a), CompiledValue::Number(b)) => a == b,
        (CompiledValue::String(a), CompiledValue::String(b)) => a == b,
        (CompiledValue::Bool(a), CompiledValue::Bool(b)) => a == b,
        (CompiledValue::Date(a), CompiledValue::Date(b)) => a == b,
        (CompiledValue::Null, CompiledValue::Null) => true,
        (CompiledValue::Undefined, CompiledValue::Undefined) => true,
        (CompiledValue::Empty, CompiledValue::Empty) => true,
        _ => false,
    };
    match op {
        33 => Ok(equal),
        34 => Ok(!equal),
        35..=38 => {
            let ord = match (lhs, rhs) {
                (CompiledValue::Number(a), CompiledValue::Number(b)) => {
                    a.partial_cmp(b).ok_or_else(|| CompiledEvalError::TypeError {
                        at,
                        op: name,
                        detail: "NaN comparison".to_string(),
                    })?
                }
                (CompiledValue::String(a), CompiledValue::String(b)) => a.cmp(b).into(),
                (CompiledValue::Date(a), CompiledValue::Date(b)) => a.cmp(b).into(),
                _ => {
                    return Err(CompiledEvalError::TypeError {
                        at,
                        op: name,
                        detail: format!("cannot order {:?} and {:?}", lhs, rhs),
                    });
                }
            };
            Ok(match op {
                35 => ord.is_gt(),
                36 => ord.is_lt(),
                37 => ord.is_ge(),
                _ => ord.is_le(),
            })
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIMPLE_IMAGE: &str = concat!(
        "\u{feff}{1,\r\n",
        "{\"Cmd\",12,4294967295,\r\n",
        "{1,10},\r\n",
        "{4,0},\r\n",
        "{17,0},\r\n",
        "{45,0},\r\n",
        "{39,6},\r\n",
        "{1,12},\r\n",
        "{4,1},\r\n",
        "{17,0},\r\n",
        "{45,0},\r\n",
        "{17,0},\r\n",
        "{22,0},\r\n",
        "{22,0}},\r\n",
        "{\"Const\",2,\r\n",
        "{\"S\",\"Привет\"},\r\n",
        "{\"N\",41}},\r\n",
        "{\"Var\",1,\r\n",
        "{\"Общий\",2,-1}},\r\n",
        "{\"Proc\",2,\r\n",
        "{\"ФункцияТест\",17,1,0,\r\n",
        "{\"Var\",2,\r\n",
        "{\"Арг\",13,-1},\r\n",
        "{\"Местная\",1,-1}},\r\n",
        "{\"DefPrm\",1,\r\n",
        "{\"B\",0}}},\r\n",
        "{\"ВнешняяФункция\",33,2,0}}\r\n",
        "}",
    );

    fn s_const(s: &str) -> String {
        format!("{{\"S\",\"{}\"}}", s.replace('"', "\"\""))
    }

    fn n_const(n: i64) -> String {
        format!("{{\"N\",{}}}", n)
    }

    fn no_value() -> String {
        "{\"\"}".to_string()
    }

    fn var_entry(name: &str, flags: u32, extra: i64) -> String {
        format!("{{\"{}\",{},{}}}", name, flags, extra)
    }

    fn build_section(tag: &str, items: &[String]) -> String {
        let mut parts = vec![format!("\"{}\"", tag), items.len().to_string()];
        parts.extend(items.iter().cloned());
        format!("{{{}}}", parts.join(",\r\n"))
    }

    fn proc_entry(
        name: &str,
        flags: u32,
        param_count: usize,
        entry: usize,
        locals: &[String],
        defaults: &[String],
    ) -> String {
        let mut parts = vec![
            format!("\"{}\"", name),
            flags.to_string(),
            param_count.to_string(),
            entry.to_string(),
        ];
        if !locals.is_empty() {
            parts.push(build_section("Var", locals));
        }
        if !defaults.is_empty() {
            parts.push(build_section("DefPrm", defaults));
        }
        format!("{{{}}}", parts.join(",\r\n"))
    }

    fn build_image(
        commands: &[(u32, i64)],
        consts: &[String],
        vars: &[String],
        procs: &[String],
    ) -> String {
        let mut cmd_parts = vec![
            "\"Cmd\"".to_string(),
            commands.len().to_string(),
            (u32::MAX as u64).to_string(),
        ];
        cmd_parts.extend(
            commands
                .iter()
                .map(|(op, arg)| format!("{{{},{}}}", op, arg)),
        );
        let cmd_section = format!("{{{}}}", cmd_parts.join(",\r\n"));
        let const_section = build_section("Const", consts);
        let var_section = build_section("Var", vars);
        let proc_section = build_section("Proc", procs);
        format!(
            "\u{feff}{{1,\r\n{},\r\n{},\r\n{},\r\n{}}}",
            cmd_section, const_section, var_section, proc_section
        )
    }

    fn eval_image() -> String {
        // One module with a module-level global and several small routines.
        // Commands are a flat (opcode, arg) stream exactly as compiled by 1C.
        let mut c: Vec<(u32, i64)> = Vec::new();
        // 0..7: Увеличить() -> global Счётчик = Счётчик + 1; return it
        let inc_entry = c.len();
        c.extend([
            (2, 0), // LdVar Счётчик
            (2, 0),
            (4, 0), // LdConst 1
            (24, 0), // Add
            (16, 0), // Assign
            (2, 0),
            (17, 0), // Ret
            (45, 0), // BlckEnd
        ]);
        // 8..12: Удвоить(X) -> X * 2
        let double_entry = c.len();
        c.extend([
            (3, 0), // LdLoc X
            (4, 1), // LdConst 2
            (26, 0), // Mul
            (17, 0),
            (45, 0),
        ]);
        // 13..20: Вычислить(A) -> Удвоить(A + 5)
        let calc_entry = c.len();
        c.extend([
            (3, 0),
            (4, 2), // LdConst 5
            (24, 0),
            (18, 1), // ArgNum 1
            (19, 1), // CallLoc 1 (Удвоить)
            (5, 0),  // LdRet
            (17, 0),
            (45, 0),
        ]);
        // 21..45: Сумма(N) -> sum 1..N
        let sum_entry = c.len();
        c.extend([
            (3, 1), // i
            (4, 0), // 1
            (16, 0),
            (3, 2), // s
            (4, 3), // 0
            (16, 0),
            (3, 1), // loop: i
            (3, 0), // N
            (38, 0), // Lte
            (40, 0), // JmpFalse -> loop end (patched below)
            (3, 2),
            (3, 2),
            (3, 1),
            (24, 0),
            (16, 0), // s = s + i
            (3, 1),
            (3, 1),
            (4, 0), // 1
            (24, 0),
            (16, 0), // i = i + 1
            (39, 0), // Jmp -> loop start (patched below)
            (3, 2), // loop end: s
            (17, 0),
            (45, 0),
            (22, 0),
        ]);
        // 46..56: Условие(X) -> "положительное" / "не положительное"
        let cond_entry = c.len();
        c.extend([
            (3, 0),
            (4, 3), // 0
            (35, 0), // Gt
            (40, 0), // JmpFalse -> else branch (patched below)
            (4, 4),  // "положительное"
            (17, 0),
            (45, 0),
            (4, 5), // "не положительное"
            (17, 0),
            (45, 0),
            (22, 0),
        ]);
        // 57..61: ВызватьВнешнюю() -> CallLoc 6 (external proc)
        let external_call_entry = c.len();
        c.extend([
            (18, 0),
            (19, 6),
            (5, 0),
            (17, 0),
            (45, 0),
        ]);

        assert_eq!(inc_entry, 0);
        assert_eq!(double_entry, 8);
        assert_eq!(calc_entry, 13);
        assert_eq!(sum_entry, 21);
        assert_eq!(cond_entry, 46);
        assert_eq!(external_call_entry, 57);
        assert_eq!(c.len(), 62);
        // Jump targets in Cmd are absolute command indices.
        c[sum_entry + 9] = (40, (sum_entry + 21) as i64);
        c[sum_entry + 20] = (39, (sum_entry + 6) as i64);
        c[cond_entry + 3] = (40, (cond_entry + 7) as i64);
        assert_eq!(c[sum_entry + 9], (40, 42));
        assert_eq!(c[sum_entry + 20], (39, 27));
        assert_eq!(c[cond_entry + 3], (40, 53));

        let consts = vec![
            n_const(1),  // 0
            n_const(2),  // 1
            n_const(5),  // 2
            n_const(0),  // 3
            s_const("положительное"),     // 4
            s_const("не положительное"),  // 5
        ];
        let vars = vec![var_entry("Счётчик", 2, -1)];
        let procs = vec![
            proc_entry("Увеличить", 17, 0, inc_entry, &[], &[]),
            proc_entry(
                "Удвоить",
                17,
                1,
                double_entry,
                &[var_entry("X", 13, -1)],
                &[no_value()],
            ),
            proc_entry(
                "Вычислить",
                17,
                1,
                calc_entry,
                &[var_entry("A", 13, -1)],
                &[no_value()],
            ),
            proc_entry(
                "Сумма",
                17,
                1,
                sum_entry,
                &[
                    var_entry("N", 13, -1),
                    var_entry("i", 1, -1),
                    var_entry("s", 1, -1),
                ],
                &[n_const(0)],
            ),
            proc_entry(
                "Условие",
                17,
                1,
                cond_entry,
                &[var_entry("X", 13, -1)],
                &[no_value()],
            ),
            proc_entry(
                "ВызватьВнешнюю",
                17,
                0,
                external_call_entry,
                &[],
                &[],
            ),
            proc_entry("ВнешняяФункция", 33, 2, 0, &[], &[]),
        ];
        build_image(&c, &consts, &vars, &procs)
    }

    #[test]
    fn parses_synthetic_image_and_recovers_model() {
        let image = SIMPLE_IMAGE.as_bytes();
        let info = b"\xEF\xBB\xBF{3,2,0,\"\",0}";
        let module = CompiledModule::from_image_with_info(image, Some(info)).unwrap();
        assert_eq!(module.version, 1);
        assert_eq!(module.entry_point, None);
        assert_eq!(module.commands.len(), 12);
        assert_eq!(module.commands[0], CompiledCommand { opcode: 1, arg: 10 });
        assert_eq!(
            module.consts,
            vec![
                CompiledConst::String("Привет".into()),
                CompiledConst::Number(41.0),
            ]
        );
        assert_eq!(module.vars.len(), 1);
        assert_eq!(module.vars[0].name, "Общий");
        assert_eq!(module.vars[0].flags, 2);
        assert_eq!(module.procs.len(), 2);
        assert_eq!(module.procs[0].name, "ФункцияТест");
        assert!(module.procs[0].is_function());
        assert!(module.procs[0].is_exported());
        assert!(!module.procs[0].is_external());
        assert_eq!(module.procs[0].parameter_names(), vec!["Арг"]);
        assert_eq!(
            module.procs[0].signature(),
            "Функция ФункцияТест(Арг) Экспорт"
        );
        assert_eq!(module.procs[0].defaults, vec![CompiledConst::Bool(false)]);
        assert_eq!(module.procs[0].locals.len(), 2);
        assert!(module.procs[0].locals[0].is_by_value());
        assert!(module.procs[0].locals[1].is_local());
        assert!(module.procs[1].is_external());
        assert_eq!(module.procs[1].signature(), "Функция ВнешняяФункция(arg1, arg2)");
        assert_eq!(module.body_range(0), Some(0..12));
        assert_eq!(module.body_range(1), None);

        let counts = module.counts();
        assert_eq!(counts.commands, 12);
        assert_eq!(counts.consts, 2);
        assert_eq!(counts.vars, 1);
        assert_eq!(counts.procs, 2);
        assert_eq!(counts.compiled_procs, 1);
        assert_eq!(counts.external_procs, 1);
        assert_eq!(counts.proc_params, 3);
        assert_eq!(counts.proc_locals, 2);

        let info = module.info.as_ref().unwrap();
        assert_eq!(info.text, "{3,2,0,\"\",0}");
        assert_eq!(info.format_version(), Some(3));
        assert_eq!(info.module_kind(), Some(2));
        let summary = module.summary_line();
        assert!(summary.contains("12 cmds"), "{}", summary);
        assert!(summary.contains("1 compiled, 1 external"), "{}", summary);
    }

    #[test]
    fn pretty_dump_contains_annotated_disassembly() {
        let module = CompiledModule::from_image_bytes(SIMPLE_IMAGE.as_bytes()).unwrap();
        let dump = module.pretty_dump();
        assert!(dump.contains("Const (2):"), "{}", dump);
        assert!(dump.contains("\"Привет\""), "{}", dump);
        assert!(
            dump.contains("Proc[0] Функция ФункцияТест(Арг) Экспорт @0..12"),
            "{}",
            dump
        );
        assert!(dump.contains("LineNum"), "{}", dump);
        assert!(dump.contains("BlckEnd"), "{}", dump);
        assert!(dump.contains("Jmp"), "{}", dump);
        assert!(
            dump.contains("Proc[1] Функция ВнешняяФункция(arg1, arg2) [внешняя, без тела]"),
            "{}",
            dump
        );
        assert_eq!(dump, module.dump());
    }

    #[test]
    fn parses_real_shaped_const_and_proc_variants() {
        // Const kinds observed in real images: S, N, D; DefPrm: "", S, N, B,
        // U, D. Unknown constant kinds are preserved instead of guessed.
        let image = concat!(
            "\u{feff}{1,",
            "{\"Cmd\",2,4294967295,{4,0},{45,0}},",
            "{\"Const\",4,{\"S\",\"x\"},{\"N\",2.5},{\"D\",10101010101},{\"X\",7}},",
            "{\"Var\",1,{\"V\",2,-1}},",
            "{\"Proc\",1,{\"P\",0,3,0,",
            "{\"Var\",3,{\"a\",5,-1},{\"b\",13,-1},{\"c\",1,-1}},",
            "{\"DefPrm\",3,{\"\"},{\"S\",\"\"},{\"U\"}}}}",
            "}"
        );
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(module.consts[0], CompiledConst::String("x".into()));
        assert_eq!(module.consts[1], CompiledConst::Number(2.5));
        assert_eq!(module.consts[2], CompiledConst::Date(10101010101));
        assert_eq!(
            module.consts[3],
            CompiledConst::Other {
                kind: "X".into(),
                raw: "7".into(),
            }
        );
        let p = &module.procs[0];
        assert!(p.is_procedure());
        assert!(!p.is_exported());
        assert_eq!(p.signature(), "Процедура P(a, b, c)");
        assert_eq!(
            p.defaults,
            vec![
                CompiledConst::NoValue,
                CompiledConst::String(String::new()),
                CompiledConst::Undefined,
            ]
        );
        assert_eq!(CompiledConst::NoValue.to_string(), "<нет значения>");
        assert_eq!(CompiledConst::Bool(true).to_string(), "Истина");
        assert_eq!(CompiledConst::Null.to_string(), "Null");
    }

    #[test]
    fn rejects_malformed_images_with_explicit_errors() {
        let cases = [
            ("{1,", "V8 parse"),
            (
                "{2,{\"Cmd\",0,4294967295}}",
                "unsupported compiled module image version",
            ),
            ("{1,{\"Bogus\",0}}", "unknown compiled module section"),
            (
                "{1,{\"Cmd\",2,4294967295,{1,1}}}",
                "Cmd count mismatch",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1}}}",
                "must have 2 fields",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1,0}},{\"Const\",2,{\"S\",\"x\"}}}",
                "Const count mismatch",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1,0}},{\"Proc\",1,{\"P\",17,0,5}}}",
                "outside the 1 command stream",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1,0}},{\"Proc\",1,{\"P\",17,1,0}}}",
                "declares 1 parameters but has 0 local variables",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1,0}},{\"Proc\",1,{\"P\",17,1,0,{\"Var\",1,{\"x\",13,-1}}}}}",
                "1 parameters but 0 default values",
            ),
            (
                "{1,{\"Cmd\",1,4294967295,{1,0}},{\"Proc\",1,{\"P\",17,0,0,{\"Other\",1}}}}",
                "unknown field `Other`",
            ),
        ];
        for (image, expected) in cases {
            let err = CompiledModule::from_image_bytes(image.as_bytes())
                .expect_err("malformed image must fail");
            assert!(
                err.contains(expected),
                "expected {:?} in error {:?}",
                expected,
                err
            );
        }
    }

    #[test]
    fn evaluator_runs_arithmetic_defaults_locals_and_local_calls() {
        let module = CompiledModule::from_image_bytes(eval_image().as_bytes()).unwrap();
        assert_eq!(module.procs[0].name, "Увеличить");
        assert_eq!(module.procs[1].name, "Удвоить");
        assert_eq!(
            module.eval_proc("Вычислить", &[CompiledValue::Number(2.0)]).unwrap(),
            CompiledValue::Number(14.0)
        );
        assert_eq!(
            module.eval_proc("Удвоить", &[CompiledValue::Number(4.0)]).unwrap(),
            CompiledValue::Number(8.0)
        );
        // Case-insensitive procedure lookup (1C identifiers).
        assert_eq!(
            module.eval_proc("вычислить", &[CompiledValue::Number(0.0)]).unwrap(),
            CompiledValue::Number(10.0)
        );
        // Missing required argument is an explicit error.
        let err = module.eval_proc("Удвоить", &[]).unwrap_err();
        assert!(matches!(err, CompiledEvalError::Arity { .. }), "{}", err);
        // Too many arguments is an explicit error.
        let err = module
            .eval_proc("Удвоить", &[CompiledValue::Number(1.0), CompiledValue::Number(2.0)])
            .unwrap_err();
        assert!(matches!(err, CompiledEvalError::Arity { .. }), "{}", err);
    }

    #[test]
    fn evaluator_handles_conditions_and_loops() {
        let module = CompiledModule::from_image_bytes(eval_image().as_bytes()).unwrap();
        assert_eq!(
            module.eval_proc("Условие", &[CompiledValue::Number(3.0)]).unwrap(),
            CompiledValue::String("положительное".into())
        );
        assert_eq!(
            module.eval_proc("Условие", &[CompiledValue::Number(0.0)]).unwrap(),
            CompiledValue::String("не положительное".into())
        );
        assert_eq!(
            module.eval_proc("Сумма", &[CompiledValue::Number(3.0)]).unwrap(),
            CompiledValue::Number(6.0)
        );
        assert_eq!(
            module.eval_proc("Сумма", &[CompiledValue::Number(10.0)]).unwrap(),
            CompiledValue::Number(55.0)
        );
        // Default N = 0: loop body never runs, result is 0.
        assert_eq!(
            module.eval_proc("Сумма", &[]).unwrap(),
            CompiledValue::Number(0.0)
        );
    }

    #[test]
    fn evaluator_persists_module_globals_across_calls() {
        let module = CompiledModule::from_image_bytes(eval_image().as_bytes()).unwrap();
        let mut vm = CompiledVm::new(&module);
        assert_eq!(vm.globals(), &[CompiledValue::Undefined]);
        // Module variables start as Undefined in 1C; seed the counter with 0
        // before the first increment.
        vm.globals_mut()[0] = CompiledValue::Number(0.0);
        assert_eq!(
            vm.call("Увеличить", &[]).unwrap(),
            CompiledValue::Number(1.0)
        );
        assert_eq!(
            vm.call("Увеличить", &[]).unwrap(),
            CompiledValue::Number(2.0)
        );
        assert_eq!(vm.globals(), &[CompiledValue::Number(2.0)]);
        vm.globals_mut()[0] = CompiledValue::Number(10.0);
        assert_eq!(
            vm.call("Увеличить", &[]).unwrap(),
            CompiledValue::Number(11.0)
        );
    }

    #[test]
    fn evaluator_reports_unsupported_constructs_without_guessing() {
        let module = CompiledModule::from_image_bytes(eval_image().as_bytes()).unwrap();
        let err = module.eval_proc("ВызватьВнешнюю", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::UnsupportedRoutine { name } if name == "ВнешняяФункция"),
            "unexpected error: {}",
            err
        );
        let err = module.eval_proc("НетТакой", &[]).unwrap_err();
        assert!(matches!(err, CompiledEvalError::UnknownProcedure { .. }));

        // Division by zero and arithmetic type errors.
        let consts = vec![n_const(0), s_const("abc")];
        let procs = vec![
            proc_entry(
                "Деление",
                17,
                1,
                0,
                &[var_entry("x", 13, -1)],
                &[no_value()],
            ),
            proc_entry(
                "СтрокаМинус",
                17,
                1,
                5,
                &[var_entry("x", 13, -1)],
                &[no_value()],
            ),
        ];
        let commands = [
            (3, 0), (4, 0), (27, 0), (17, 0), (45, 0), // x / 0
            (3, 0), (4, 1), (25, 0), (17, 0), (45, 0), // x - "abc"
        ];
        let image = build_image(&commands, &consts, &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = m
            .eval_proc("Деление", &[CompiledValue::Number(1.0)])
            .unwrap_err();
        assert!(
            matches!(err, CompiledEvalError::DivisionByZero { .. }),
            "{}",
            err
        );
        let err = m
            .eval_proc("СтрокаМинус", &[CompiledValue::Number(1.0)])
            .unwrap_err();
        assert!(
            matches!(err, CompiledEvalError::TypeError { op: "Sub", .. }),
            "{}",
            err
        );

        // LdProp is now handled: without a target on stack it fails explicitly.
        let procs = vec![proc_entry("Prop", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[(12, 0), (45, 0)],
            &[s_const("x")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = m.eval_proc("Prop", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::StackUnderflow { .. }),
            "unexpected error: {}",
            err
        );

        // Unsupported opcode (Exec) is still reported with its mnemonic.
        let procs = vec![proc_entry("ExecOp", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[(52, 0), (45, 0)],
            &[],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = m.eval_proc("ExecOp", &[]).unwrap_err();
        assert!(
            matches!(
                &err,
                CompiledEvalError::UnsupportedOpcode {
                    opcode: 52,
                    mnemonic,
                    ..
                } if mnemonic == "Exec"
            ),
            "unexpected error: {}",
            err
        );
        // Unsupported method call is explicit.
        let procs = vec![proc_entry("Method", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[(18, 0), (21, 0), (45, 0)],
            &[s_const("Найти")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = m.eval_proc("Method", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::UnsupportedMethod { method } if method == "Найти"),
            "unexpected error: {}",
            err
        );

        // Step limit stops infinite Jmp loops explicitly.
        let procs = vec![proc_entry("Вечно", 17, 0, 0, &[], &[])];
        let image = build_image(&[(39, 0), (45, 0)], &[], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let mut vm = CompiledVm::with_step_limit(&m, 50);
        let err = vm.call("Вечно", &[]).unwrap_err();
        assert!(
            matches!(err, CompiledEvalError::StepLimitExceeded { limit: 50 }),
            "{}",
            err
        );
    }

    #[test]
    fn evaluator_short_circuits_logic_and_uses_defaults() {
        let procs = vec![
            proc_entry("Или", 17, 0, 0, &[], &[]),
            proc_entry("И", 17, 0, 6, &[], &[]),
        ];
        let commands = [
            (7, 0),  // 0: LdTrue
            (31, 4), // 1: Or -> 4 (keeps true)
            (6, 0),  // 2: LdFalse (skipped)
            (17, 0), // 3: Ret
            (17, 0), // 4: Ret (target)
            (45, 0), // 5: BlckEnd
            (6, 0),  // 6: LdFalse
            (30, 10), // 7: And -> 10 (keeps false)
            (7, 0),  // 8: LdTrue (skipped)
            (17, 0), // 9: Ret
            (17, 0), // 10: Ret (target)
            (45, 0), // 11: BlckEnd
        ];
        let image = build_image(&commands, &[], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            m.eval_proc("Или", &[]).unwrap(),
            CompiledValue::Bool(true)
        );
        assert_eq!(
            m.eval_proc("И", &[]).unwrap(),
            CompiledValue::Bool(false)
        );

        let procs = vec![
            proc_entry(
                "ПоУмолчанию",
                17,
                1,
                0,
                &[var_entry("x", 13, -1)],
                &[n_const(7)],
            ),
            proc_entry(
                "НетЗначения",
                17,
                1,
                3,
                &[var_entry("x", 13, -1)],
                &[no_value()],
            ),
        ];
        let commands = [(3, 0), (17, 0), (45, 0), (3, 0), (17, 0), (45, 0)];
        let image = build_image(&commands, &[], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            m.eval_proc("ПоУмолчанию", &[]).unwrap(),
            CompiledValue::Number(7.0)
        );
        assert_eq!(
            m.eval_proc("ПоУмолчанию", &[CompiledValue::Number(3.0)])
                .unwrap(),
            CompiledValue::Number(3.0)
        );
        let err = m.eval_proc("НетЗначения", &[]).unwrap_err();
        assert!(matches!(err, CompiledEvalError::Arity { .. }), "{}", err);
    }

    struct MockHost {
        props: std::collections::BTreeMap<(u64, String), CompiledValue>,
        indices: std::collections::BTreeMap<(u64, String), CompiledValue>,
        calls: Vec<String>,
    }

    impl MockHost {
        fn new() -> Self {
            Self { props: std::collections::BTreeMap::new(), indices: std::collections::BTreeMap::new(), calls: Vec::new() }
        }
    }

    fn idx_key(index: &CompiledValue) -> String {
        match index {
            CompiledValue::Number(n) => format!("n:{}", n),
            CompiledValue::String(s) => format!("s:{}", s),
            CompiledValue::Bool(b) => format!("b:{}", b),
            _ => format!("{:?}", index),
        }
    }

    impl CompiledHost for MockHost {
        fn get_global(&mut self, name: &str) -> Option<CompiledValue> {
            if name.eq_ignore_ascii_case("GHost") { Some(CompiledValue::Number(7.0)) } else { None }
        }
        fn call_function(&mut self, name: &str, args: &[CompiledValue]) -> Result<CompiledValue, String> {
            self.calls.push(format!("fn:{}", name));
            match name {
                "AddOne" => {
                    let n = match args.get(0) { Some(CompiledValue::Number(n)) => *n, _ => return Err("bad arg".into()) };
                    Ok(CompiledValue::Number(n + 1.0))
                }
                "MakeArray" => Ok(CompiledValue::Array(vec![CompiledValue::Number(10.0), CompiledValue::Number(20.0)])),
                _ => Err(format!("unknown function {}", name)),
            }
        }
        fn call_method(&mut self, target: &CompiledValue, name: &str, args: &[CompiledValue]) -> Result<CompiledValue, String> {
            self.calls.push(format!("m:{}:{}", match target { CompiledValue::HostRef(id)=>id.to_string(), _=>"?".into() }, name));
            if name.eq_ignore_ascii_case("Get") { return Ok(CompiledValue::Number(42.0)); }
            if name.eq_ignore_ascii_case("Sum") {
                let a = match args.get(0) { Some(CompiledValue::Number(n)) => *n, _ => 0.0 };
                let b = match args.get(1) { Some(CompiledValue::Number(n)) => *n, _ => 0.0 };
                return Ok(CompiledValue::Number(a + b));
            }
            Err(format!("unknown method {}", name))
        }
        fn get_property(&mut self, target: &CompiledValue, name: &str) -> Result<CompiledValue, String> {
            let id = match target { CompiledValue::HostRef(id) => *id, _ => return Err("not host ref".into()) };
            self.props.get(&(id, name.to_string())).cloned().ok_or_else(|| format!("no prop {}", name))
        }
        fn set_property(&mut self, target: &CompiledValue, name: &str, value: CompiledValue) -> Result<(), String> {
            let id = match target { CompiledValue::HostRef(id) => *id, _ => return Err("not host ref".into()) };
            self.props.insert((id, name.to_string()), value);
            Ok(())
        }
        fn get_index(&mut self, target: &CompiledValue, index: &CompiledValue) -> Result<CompiledValue, String> {
            let id = match target { CompiledValue::HostRef(id) => *id, CompiledValue::Array(items) => {
                let i = match index { CompiledValue::Number(n) => *n as usize, _ => return Err("bad index".into()) };
                return items.get(i).cloned().ok_or_else(|| "oob".into());
            }, _ => return Err("not indexable".into()) };
            self.indices.get(&(id, idx_key(index))).cloned().ok_or_else(|| "no index".into())
        }
        fn set_index(&mut self, target: &CompiledValue, index: &CompiledValue, value: CompiledValue) -> Result<(), String> {
            let id = match target { CompiledValue::HostRef(id) => *id, _ => return Err("not indexable".into()) };
            self.indices.insert((id, idx_key(index)), value);
            Ok(())
        }
        fn construct(&mut self, name: &str, args: &[CompiledValue]) -> Result<CompiledValue, String> {
            self.calls.push(format!("new:{}", name));
            if name.eq_ignore_ascii_case("Thing") {
                let id = 100 + args.len() as u64;
                return Ok(CompiledValue::HostRef(id));
            }
            Err(format!("unknown ctor {}", name))
        }
        fn iterate(&mut self, value: &CompiledValue) -> Result<Vec<CompiledValue>, String> {
            match value {
                CompiledValue::Array(items) => Ok(items.clone()),
                CompiledValue::HostRef(77) => Ok(vec![CompiledValue::Number(1.0), CompiledValue::Number(2.0), CompiledValue::Number(3.0)]),
                _ => Err("not iterable".into()),
            }
        }
    }

    #[test]
    fn evaluator_supports_goto_and_temps() {
        // Goto skips over bad return and jumps to label.
        // Temps: PutTmp/LdTmp/PopTmp.
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[
                (4, 0),  // 0 LdConst 1
                (48, 0), // 1 PutTmp 0
                (42, 4), // 2 Goto 4
                (4, 1),  // 3 LdConst 999 (skipped)
                (49, 0), // 4 LdTmp 0
                (50, 0), // 5 PopTmp 0
                (17, 0), // 6 Ret
                (45, 0), // 7 BlckEnd
            ],
            &[n_const(1), n_const(999)],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let v = m.eval_proc("F", &[]).unwrap();
        assert_eq!(v, CompiledValue::Number(1.0));
    }

    #[test]
    fn evaluator_supports_inc_mutating_local() {
        // Inc should mutate local and not push.
        let procs = vec![proc_entry("F", 17, 0, 0, &[var_entry("i", 1, -1)], &[])];
        let image = build_image(
            &[
                (3, 0),  // 0 LdLoc i (ref)
                (4, 0),  // 1 LdConst 5
                (16, 0), // 2 Assign  i = 5
                (3, 0),  // 3 LdLoc i (ref)
                (43, 1), // 4 Inc 1   (i = i+1, no push)
                (3, 0),  // 5 LdLoc i
                (17, 0), // 6 Ret
                (45, 0), // 7 BlckEnd
            ],
            &[n_const(5)],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let v = m.eval_proc("F", &[]).unwrap();
        assert_eq!(v, CompiledValue::Number(6.0));
    }

    #[test]
    fn evaluator_supports_callproc_callfunc_by_name_and_host() {
        // Local call by name (CallFunc const "B") and host function call.
        let procs = vec![
            proc_entry("A", 17, 0, 0, &[], &[]),
            proc_entry("B", 17, 1, 7, &[var_entry("x", 13, -1)], &[no_value()]),
        ];
        // A: ArgNum 1; LdConst 10; CallFunc "B"; LdRet; Ret; BlckEnd
        // B: LdLoc x; LdConst 2; Add; Ret; BlckEnd
        let image = build_image(
            &[
                (18, 1), // 0 ArgNum 1
                (4, 1),  // 1 LdConst 10
                (21, 0), // 2 CallFunc "B"
                (5, 0),  // 3 LdRet
                (17, 0), // 4 Ret
                (45, 0), // 5 BlckEnd
                (22, 0), // 6 End (padding)
                (3, 0),  // 7 LdLoc x
                (4, 2),  // 8 LdConst 2
                (24, 0), // 9 Add
                (17, 0), // 10 Ret
                (45, 0), // 11 BlckEnd
            ],
            &[s_const("B"), n_const(10), n_const(2)],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let v = m.eval_proc("A", &[]).unwrap();
        assert_eq!(v, CompiledValue::Number(12.0));

        // Host function call by name
        let procs2 = vec![proc_entry("C", 17, 0, 0, &[], &[])];
        let image2 = build_image(
            &[
                (18, 1), // ArgNum 1
                (4, 1),  // 5
                (21, 0), // CallFunc "AddOne"
                (5, 0),
                (17, 0),
                (45, 0),
            ],
            &[s_const("AddOne"), n_const(5)],
            &[],
            &procs2,
        );
        let m2 = CompiledModule::from_image_bytes(image2.as_bytes()).unwrap();
        let mut host = MockHost::new();
        let mut vm = CompiledVm::with_host(&m2, &mut host);
        let v2 = vm.call("C", &[]).unwrap();
        assert_eq!(v2, CompiledValue::Number(6.0));
    }

    #[test]
    fn evaluator_supports_new_prop_index_and_method_via_host() {
        let mut host = MockHost::new();
        // Program: obj = New Thing(); obj.Name = "ok"; return obj.Name
        let procs = vec![proc_entry("F", 17, 0, 0, &[var_entry("obj", 1, -1)], &[])];
        let image = build_image(
            &[
                (3, 0),  // 0 LdLoc obj (target)
                (18, 0), // 1 ArgNum 0
                (51, 0), // 2 New "Thing"
                (16, 0), // 3 Assign obj = new
                (3, 0),  // 4 LdLoc obj (target for prop set)
                (12, 1), // 5 LdProp "Name"
                (4, 2),  // 6 LdConst "ok"
                (16, 0), // 7 Assign prop = "ok"
                (3, 0),  // 8 LdLoc obj
                (12, 1), // 9 LdProp "Name"
                (17, 0), // 10 Ret (reads prop via pop_value)
                (45, 0), // 11 BlckEnd
            ],
            &[s_const("Thing"), s_const("Name"), s_const("ok")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let mut vm = CompiledVm::with_host(&m, &mut host);
        let v = vm.call("F", &[]).unwrap();
        assert_eq!(v, CompiledValue::String("ok".to_string()));

        // Index set/get on HostRef
        let mut host2 = MockHost::new();
        let procs2 = vec![proc_entry("G", 17, 0, 0, &[var_entry("obj", 1, -1)], &[])];
        let image2 = build_image(
            &[
                (3,0), (18,0), (51,0), (16,0), // obj = New Thing()
                (3,0), (4,1), (13,0), (4,2), (16,0), // obj[1] = 99  (LdLoc obj, LdConst 1, LdIndex, LdConst 99, Assign)
                (3,0), (4,1), (13,0), (17,0), (45,0), // return obj[1]
            ],
            &[s_const("Thing"), n_const(1), n_const(99)],
            &[],
            &procs2,
        );
        let m2 = CompiledModule::from_image_bytes(image2.as_bytes()).unwrap();
        let mut vm2 = CompiledVm::with_host(&m2, &mut host2);
        let v2 = vm2.call("G", &[]).unwrap();
        assert_eq!(v2, CompiledValue::Number(99.0));
    }

    #[test]
    fn evaluator_supports_try_raise_endtry() {
        // BeginTry -> catch; Raise; should jump to catch and return 7.
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[
                (44, 5), // 0 BeginTry catch=5
                (47, 0), // 1 Raise
                (4, 0),  // 2 LdConst 1 (skipped)
                (17, 0), // 3 Ret
                (46, 0), // 4 EndTry (skipped)
                (4, 1),  // 5 catch: LdConst 7
                (17, 0), // 6 Ret
                (45, 0), // 7 BlckEnd
            ],
            &[n_const(1), n_const(7)],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let v = m.eval_proc("F", &[]).unwrap();
        assert_eq!(v, CompiledValue::Number(7.0));
    }

    #[test]
    fn evaluator_supports_iter_next_over_array() {
        // Sum array [1,2,3] using Iter/Next.
        // locals: sum(0), item(1)
        let procs = vec![proc_entry("F", 17, 0, 0, &[var_entry("sum",1,-1), var_entry("item",1,-1)], &[])];
        // 0: sum = 0
        // 4: load array const? We don't have Array const; use host MakeArray.
        let image = build_image(
            &[
                (3,0),(4,0),(16,0),          // 0-2 sum = 0
                (18,0),(21,0),(5,0),         // 3-6 call MakeArray() -> last_return
                (14,0),                      // 7 Iter (consumes array, pushes iter)
                (3,1),(15,18),               // 8-9 Next -> jump 18 when done; assigns item
                (3,0),(3,0),(3,1),(24,0),(16,0), // 10-14 sum = sum + item
                (39,8),                      // 15 Jmp back to Next (8)
                (45,0),                      // 16 (not used)
                (22,0),                      // 17
                (3,0),(17,0),(45,0),         // 18-20 return sum
            ],
            &[n_const(0), s_const("MakeArray")],
            &[],
            &procs,
        );
        // Fix: MakeArray name is const 1, but CallFunc uses arg as const index (1)
        let image = build_image(
            &[
                (3,0),(4,0),(16,0),          // 0-2 sum = 0
                (18,0),(21,1),(5,0),         // 3-5 call MakeArray() (const 1)
                (14,0),                      // 6 Iter
                (3,1),(15,17),               // 7-8 Next -> 17 when done
                (3,0),(3,0),(3,1),(24,0),(16,0), // 9-13 sum = sum + item
                (39,7),                      // 14 Jmp 7
                (45,0),                      // 15
                (22,0),                      // 16
                (3,0),(17,0),(45,0),         // 17-19 return sum
            ],
            &[n_const(0), s_const("MakeArray")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let mut host = MockHost::new();
        let mut vm = CompiledVm::with_host(&m, &mut host);
        let v = vm.call("F", &[]).unwrap();
        assert_eq!(v, CompiledValue::Number(30.0));
    }

    #[test]
    fn evaluator_supports_basic_builtins() {
        // СтрДлина("abc") = 3
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(53,0),(17,0),(45,0)], &[s_const("abc")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::Number(3.0));

        // СокрЛП
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(54,0),(17,0),(45,0)], &[s_const("  x  ")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::String("x".into()));

        // ВРег / НРег
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(61,0),(17,0),(45,0)], &[s_const("Ab")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::String("AB".into()));
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(62,0),(17,0),(45,0)], &[s_const("Ab")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::String("ab".into()));

        // ПустаяСтрока / Цел / Число / Строка
        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(65,0),(17,0),(45,0)], &[s_const("")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::Bool(true));

        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(66,0),(17,0),(45,0)], &[n_const(3)], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        // n_const makes integer number; Цел(3.0)=3.0
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::Number(3.0));

        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(70,0),(17,0),(45,0)], &[s_const("12.5")], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::Number(12.5));

        let procs = vec![proc_entry("F", 17, 0, 0, &[], &[])];
        let image = build_image(&[(4,0),(71,0),(17,0),(45,0)], &[n_const(42)], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(m.eval_proc("F", &[]).unwrap(), CompiledValue::String("42".into()));
    }

    #[test]
    fn evaluator_supports_dynamic_new_error_description_and_index_receiver() {
        // `Новый <type>`: local; type name; LdUndef; Новый 0; Assign; return.
        let procs = vec![proc_entry(
            "NewDyn",
            17,
            0,
            0,
            &[var_entry("x", 13, -1)],
            &[],
        )];
        let image = build_image(
            &[
                (3, 0),  // LdLoc x
                (4, 0),  // LdConst "Thing"
                (8, 0),  // LdUndef
                (111, 0),// Новый 0
                (16, 0), // Assign
                (3, 0),  // LdLoc x
                (17, 0), // Ret
                (45, 0), // BlckEnd
            ],
            &[s_const("Thing")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let mut host = MockHost::new();
        let mut vm = CompiledVm::with_host(&m, &mut host);
        assert_eq!(vm.call("NewDyn", &[]).unwrap(), CompiledValue::HostRef(100));
        assert!(host.calls.iter().any(|c| c == "new:Thing"));

        // `ОписаниеОшибки` inside an exception handler returns the raised text.
        let procs = vec![proc_entry("ErrText", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[
                (44, 4), // 0 BeginTry catch=4
                (4, 0),  // 1 LdConst "boom"
                (47, 0), // 2 Raise
                (17, 0), // 3 Ret
                (106, 0),// 4 ОписаниеОшибки
                (17, 0), // 5 Ret
                (45, 0), // 6 BlckEnd
            ],
            &[s_const("boom")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            m.eval_proc("ErrText", &[]).unwrap(),
            CompiledValue::String("boom".into())
        );

        // `Collection[key].Method()`: index expression is the receiver.
        let procs = vec![proc_entry(
            "IdxCall",
            17,
            1,
            0,
            &[var_entry("coll", 13, -1)],
            &[no_value()],
        )];
        let image = build_image(
            &[
                (3, 0),   // LdLoc coll
                (4, 0),   // LdConst "k"
                (13, 0),  // LdIndex
                (18, 0),  // ArgNum 0
                (21, 1),  // CallFunc "Get" (const index 1)
                (5, 0),   // LdRet
                (17, 0),  // Ret
                (45, 0),  // BlckEnd
            ],
            &[s_const("k"), s_const("Get")],
            &[],
            &procs,
        );
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let mut host = MockHost::new();
        host.indices.insert(
            (5, "s:k".into()),
            CompiledValue::HostRef(9),
        );
        let mut vm = CompiledVm::with_host(&m, &mut host);
        assert_eq!(
            vm.call("IdxCall", &[CompiledValue::HostRef(5)]).unwrap(),
            CompiledValue::Number(42.0)
        );
        assert!(host.calls.iter().any(|c| c == "m:9:Get"));
    }
}
