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
//! variable, procedure and jump-target annotations.
//!
//! `CompiledVm` executes the threaded code: constants, locals/globals/
//! temporaries, assignment, arithmetic/comparison/logic, jumps, local calls,
//! external routine calls, property/index access, method calls, constructors,
//! `Для Каждого` iteration, `Попытка`/`ВызватьИсключение` and the documented
//! platform built-in opcodes (string, date, math). Platform objects and
//! configuration-specific globals are delegated to an optional
//! [`CompiledHost`]. Anything the VM or host cannot do is returned as an
//! explicit error instead of a fabricated result; [`CompiledModule::support_stats`]
//! measures static opcode coverage of real modules.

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

/// Runtime value of the compiled-module evaluator.
///
/// Primitive 1C values plus the collection/object shapes the VM can model
/// without a host (`Массив`, `Соответствие`, `Структура`, `КлючИЗначение`,
/// iterator handles) and opaque host values ([`HostValueRef`], references,
/// platform objects) produced by a [`CompiledHost`].
#[derive(Debug, Clone, PartialEq)]
pub enum CompiledValue {
    Undefined,
    Null,
    Empty,
    Bool(bool),
    Number(f64),
    String(String),
    Date(i64),
    /// `Массив` / `СписокЗначений` element storage.
    Array(Vec<CompiledValue>),
    /// `Соответствие` entries in insertion order.
    Map(Vec<(CompiledValue, CompiledValue)>),
    /// `Структура` fields in insertion order.
    Structure(Vec<(String, CompiledValue)>),
    /// `КлючИЗначение` pair (properties `Ключ`/`Значение`).
    KeyValue(Box<CompiledValue>, Box<CompiledValue>),
    /// `Тип` value identified by its 1C type name (`Число`, `Строка`, ...).
    Type(String),
    /// Shared iterator state produced by `Iter`.
    Iterator(IteratorRef),
    /// Opaque value owned by a [`CompiledHost`].
    Host(HostValueRef),
    /// A caught/propagated 1C exception description.
    Error(String),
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

    /// 1C type name used by `ТипЗнч`/`Тип` and diagnostics.
    pub fn type_name(&self) -> &str {
        match self {
            CompiledValue::Undefined => "Неопределено",
            CompiledValue::Null => "Null",
            CompiledValue::Empty => "Неопределено",
            CompiledValue::Bool(_) => "Булево",
            CompiledValue::Number(_) => "Число",
            CompiledValue::String(_) => "Строка",
            CompiledValue::Date(_) => "Дата",
            CompiledValue::Array(_) => "Массив",
            CompiledValue::Map(_) => "Соответствие",
            CompiledValue::Structure(_) => "Структура",
            CompiledValue::KeyValue(..) => "КлючИЗначение",
            CompiledValue::Type(_) => "Тип",
            CompiledValue::Iterator(_) => "Итератор",
            CompiledValue::Host(v) => v.type_name(),
            CompiledValue::Error(_) => "ИнформацияОбОшибке",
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
            CompiledValue::Array(_) => "Массив".to_string(),
            CompiledValue::Map(_) => "Соответствие".to_string(),
            CompiledValue::Structure(_) => "Структура".to_string(),
            CompiledValue::KeyValue(..) => "КлючИЗначение".to_string(),
            CompiledValue::Type(name) => name.clone(),
            CompiledValue::Iterator(_) => "Итератор".to_string(),
            CompiledValue::Host(v) => v.display(),
            CompiledValue::Error(message) => message.clone(),
        }
    }

    /// Value used by `Булево()`: false for empty/zero values, true otherwise.
    fn to_bool(&self) -> bool {
        match self {
            CompiledValue::Undefined | CompiledValue::Null | CompiledValue::Empty => false,
            CompiledValue::Bool(b) => *b,
            CompiledValue::Number(n) => *n != 0.0,
            CompiledValue::String(s) => !s.is_empty(),
            CompiledValue::Date(d) => *d != 0,
            CompiledValue::Array(a) => !a.is_empty(),
            CompiledValue::Map(m) => !m.is_empty(),
            CompiledValue::Structure(s) => !s.is_empty(),
            _ => true,
        }
    }

    /// Value used by `ЗначениеЗаполнено()`.
    fn is_filled(&self) -> bool {
        match self {
            CompiledValue::Undefined | CompiledValue::Null | CompiledValue::Empty => false,
            CompiledValue::Bool(b) => *b,
            CompiledValue::Number(n) => *n != 0.0,
            CompiledValue::String(s) => !s.is_empty(),
            CompiledValue::Date(d) => *d != 0,
            CompiledValue::Array(a) => !a.is_empty(),
            CompiledValue::Map(m) => !m.is_empty(),
            CompiledValue::Structure(s) => !s.is_empty(),
            _ => true,
        }
    }
}

/// A platform object exposed to the VM by a [`CompiledHost`].
pub trait HostValue: std::fmt::Debug + Send + Sync {
    /// 1C type name (`СправочникСсылка.Номенклатура`, `ТаблицаЗначений`, ...).
    fn type_name(&self) -> &str;
    /// Downcast hook so hosts can recover their own payload.
    fn as_any(&self) -> &dyn std::any::Any;
    /// Text used by `Строка()`/display; defaults to the type name.
    fn display(&self) -> String {
        self.type_name().to_string()
    }
}

/// Cloneable handle to a [`HostValue`] (equality is handle identity).
#[derive(Clone)]
pub struct HostValueRef(std::sync::Arc<dyn HostValue>);

impl HostValueRef {
    pub fn new<T>(value: T) -> Self
    where
        T: HostValue + 'static,
    {
        HostValueRef(std::sync::Arc::new(value))
    }

    pub fn type_name(&self) -> &str {
        self.0.type_name()
    }

    pub fn display(&self) -> String {
        self.0.display()
    }

    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.0.as_any().downcast_ref::<T>()
    }
}

impl std::fmt::Debug for HostValueRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HostValue({})", self.0.type_name())
    }
}

impl PartialEq for HostValueRef {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Debug, Default)]
struct IterState {
    items: Vec<CompiledValue>,
    pos: usize,
}

/// Shared iterator state for `Для Каждого` loops.
///
/// The compiled code copies the iterator handle between a temporary and a
/// local variable and calls `Next` on the copy; sharing the state through an
/// `Arc` keeps both handles in sync, exactly as the 1C VM does.
#[derive(Clone)]
pub struct IteratorRef(std::sync::Arc<std::sync::Mutex<IterState>>);

impl IteratorRef {
    fn new(items: Vec<CompiledValue>) -> Self {
        IteratorRef(std::sync::Arc::new(std::sync::Mutex::new(IterState {
            items,
            pos: 0,
        })))
    }

    fn next(&self) -> Option<CompiledValue> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.pos < state.items.len() {
            let value = state.items[state.pos].clone();
            state.pos += 1;
            Some(value)
        } else {
            None
        }
    }

    fn position(&self) -> (usize, usize) {
        let state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.pos, state.items.len())
    }
}

impl std::fmt::Debug for IteratorRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (pos, len) = self.position();
        write!(f, "Iterator({}/{})", pos, len)
    }
}

impl PartialEq for IteratorRef {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Host services for compiled-module evaluation.
///
/// The VM calls these for platform features it cannot model itself: global
/// context values, object properties/indexes, method calls, external
/// routines, constructors and iteration over host collections. Every method
/// returns `Option`/`bool` so a host can decline an operation; the VM then
/// raises an explicit error instead of inventing a result.
pub trait CompiledHost {
    /// Value of a global context name (for example `Метаданные`) used when a
    /// module variable has not been initialized yet.
    fn get_global(&mut self, name: &str) -> Option<CompiledValue> {
        let _ = name;
        None
    }

    fn get_property(
        &mut self,
        receiver: &CompiledValue,
        name: &str,
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = (receiver, name);
        Ok(None)
    }

    fn set_property(
        &mut self,
        receiver: &CompiledValue,
        name: &str,
        value: CompiledValue,
    ) -> Result<bool, CompiledEvalError> {
        let _ = (receiver, name, value);
        Ok(false)
    }

    fn get_index(
        &mut self,
        receiver: &CompiledValue,
        index: &CompiledValue,
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = (receiver, index);
        Ok(None)
    }

    fn set_index(
        &mut self,
        receiver: &CompiledValue,
        index: &CompiledValue,
        value: CompiledValue,
    ) -> Result<bool, CompiledEvalError> {
        let _ = (receiver, index, value);
        Ok(false)
    }

    fn call_method(
        &mut self,
        receiver: &CompiledValue,
        name: &str,
        args: &[CompiledValue],
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = (receiver, name, args);
        Ok(None)
    }

    fn call_function(
        &mut self,
        name: &str,
        args: &[CompiledValue],
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = (name, args);
        Ok(None)
    }

    fn new_object(
        &mut self,
        class: &str,
        args: &[CompiledValue],
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = (class, args);
        Ok(None)
    }

    fn iterate(
        &mut self,
        value: &CompiledValue,
    ) -> Result<Option<Vec<CompiledValue>>, CompiledEvalError> {
        let _ = value;
        Ok(None)
    }
}

/// Errors returned by the compiled-module evaluator. Every unsupported
/// instruction/routine is an explicit error, never a made-up result.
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
    /// A platform feature was needed but no [`CompiledHost`] (or a host
    /// without that feature) is attached.
    HostUnavailable {
        operation: String,
    },
    /// A built-in function/constructor is not implemented.
    UnsupportedBuiltin {
        name: String,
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
    InvalidOperation {
        at: usize,
        op: &'static str,
        detail: String,
    },
    IndexOutOfRange {
        at: usize,
        index: i64,
        len: usize,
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
    /// An exception (`ВызватьИсключение`) that no `Попытка` caught.
    Raised {
        value: CompiledValue,
    },
}

impl CompiledEvalError {
    /// Errors a 1C `Попытка ... Исключение` block may catch. Implementation
    /// gaps (unsupported opcodes/routines/methods) are never silently caught.
    pub fn is_catchable(&self) -> bool {
        matches!(
            self,
            CompiledEvalError::Raised { .. }
                | CompiledEvalError::DivisionByZero { .. }
                | CompiledEvalError::IndexOutOfRange { .. }
                | CompiledEvalError::TypeError { .. }
        )
    }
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
            CompiledEvalError::HostUnavailable { operation } => write!(
                f,
                "no compiled-module host provides {}",
                operation
            ),
            CompiledEvalError::UnsupportedBuiltin { name } => {
                write!(f, "built-in `{}` is not supported", name)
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
            CompiledEvalError::InvalidOperation { at, op, detail } => {
                write!(f, "invalid {} at command {}: {}", op, at, detail)
            }
            CompiledEvalError::IndexOutOfRange { at, index, len } => {
                write!(f, "index {} out of range ({} items) at command {}", index, len, at)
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
            CompiledEvalError::Raised { value } => {
                write!(f, "uncaught exception: {}", value.display_1c())
            }
        }
    }
}

impl std::error::Error for CompiledEvalError {}

/// Static coverage of a module's compiled procedures.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompiledSupportStats {
    /// Compiled (body-bearing) procedures.
    pub compiled_procs: usize,
    /// Procedures whose every command uses an opcode the VM implements.
    pub supported_procs: usize,
    pub commands: usize,
    pub supported_commands: usize,
    /// Unsupported opcode mnemonic -> number of commands.
    pub unsupported_opcodes: std::collections::BTreeMap<String, usize>,
    /// External routine name -> number of call sites.
    pub external_calls: std::collections::BTreeMap<String, usize>,
}

impl CompiledSupportStats {
    pub fn proc_ratio(&self) -> f64 {
        if self.compiled_procs == 0 {
            0.0
        } else {
            self.supported_procs as f64 / self.compiled_procs as f64
        }
    }

    pub fn command_ratio(&self) -> f64 {
        if self.commands == 0 {
            0.0
        } else {
            self.supported_commands as f64 / self.commands as f64
        }
    }
}

/// Whether the VM implements this opcode (regardless of host availability).
///
/// `Формат` (110) is implemented only for a documented numeric subset
/// (`ЧДЦ`/`ЧРД`/`ЧГР`) and is therefore not counted as fully supported.
pub fn opcode_is_supported(opcode: u32) -> bool {
    matches!(opcode,
        0..=10
        | 12..=31
        | 33..=51
        | 53..=108
        | 111..=122
        | 128)
}

impl CompiledModule {
    /// Static support measurement: counts compiled procedures whose whole
    /// body uses implemented opcodes, and collects unsupported mnemonics and
    /// external routine call sites.
    pub fn support_stats(&self) -> CompiledSupportStats {
        let mut stats = CompiledSupportStats::default();
        for (index, proc) in self.procs.iter().enumerate() {
            if proc.is_external() {
                continue;
            }
            stats.compiled_procs += 1;
            let Some(range) = self.body_range(index) else {
                continue;
            };
            let mut supported = true;
            for cmd in &self.commands[range] {
                stats.commands += 1;
                if opcode_is_supported(cmd.opcode) {
                    stats.supported_commands += 1;
                } else {
                    supported = false;
                    *stats
                        .unsupported_opcodes
                        .entry(cmd.mnemonic())
                        .or_default() += 1;
                }
                if cmd.opcode == 19 {
                    if let Some(target) = self.procs.get(cmd.arg as usize) {
                        if target.is_external() {
                            *stats
                                .external_calls
                                .entry(target.name.clone())
                                .or_default() += 1;
                        }
                    }
                }
            }
            if supported {
                stats.supported_procs += 1;
            }
        }
        stats
    }
}

#[derive(Debug, Clone)]
enum StackItem {
    Value(CompiledValue),
    Local(usize),
    Global(usize),
    Temp(usize),
    Property {
        receiver: Box<StackItem>,
        name: String,
    },
    Index {
        receiver: Box<StackItem>,
        index: CompiledValue,
    },
}

struct Handler {
    ip: usize,
    stack_len: usize,
    temps_len: usize,
}

struct Frame {
    locals: Vec<CompiledValue>,
    result: CompiledValue,
    last_return: CompiledValue,
    pending_args: Option<usize>,
    temps: Vec<CompiledValue>,
    handlers: Vec<Handler>,
    last_error: Option<CompiledValue>,
}

enum Step {
    Next,
    Jump(usize),
    Return(CompiledValue),
}

/// Stack-VM evaluator for compiled modules.
///
/// Supported instructions: constants/locals/globals/temporaries, assignment,
/// arithmetic/comparison/logic, jumps, local calls, external routine calls,
/// property/index access, method calls, constructors, iteration
/// (`Iter`/`Next`), exceptions (`BeginTry`/`EndTry`/`Raise`/`BlckEnd`) and the
/// documented platform built-in opcodes (`СтрДлина`, `Лев`, `Найти`, date
/// component functions, math functions, ...).
///
/// Platform objects, configuration-specific globals and external routines are
/// delegated to an optional [`CompiledHost`]. Everything the VM (or host)
/// cannot do is an explicit error; no result is guessed. Parameters are
/// passed by value; by-reference (`non-Знач`) parameter mutation is not
/// modeled.
pub struct CompiledVm<'a> {
    module: &'a CompiledModule,
    host: Option<&'a mut dyn CompiledHost>,
    globals: Vec<CompiledValue>,
    steps: usize,
    step_limit: usize,
    max_depth: usize,
}

impl<'a> CompiledVm<'a> {
    pub fn new(module: &'a CompiledModule) -> Self {
        CompiledVm {
            module,
            host: None,
            globals: vec![CompiledValue::Undefined; module.vars.len()],
            steps: 0,
            step_limit: 1_000_000,
            max_depth: 64,
        }
    }

    /// Attach a host providing platform globals/objects/methods.
    pub fn with_host(module: &'a CompiledModule, host: &'a mut dyn CompiledHost) -> Self {
        let mut vm = Self::new(module);
        vm.host = Some(host);
        vm
    }

    pub fn with_step_limit(module: &'a CompiledModule, step_limit: usize) -> Self {
        let mut vm = Self::new(module);
        vm.step_limit = step_limit.max(1);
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
        let commands_len = self.module.commands.len();
        if start >= commands_len {
            return Err(CompiledEvalError::BadJumpTarget {
                at: start,
                target: start as i64,
                len: commands_len,
            });
        }
        let mut frame = Frame {
            locals,
            result: CompiledValue::Undefined,
            last_return: CompiledValue::Undefined,
            pending_args: None,
            temps: Vec::new(),
            handlers: Vec::new(),
            last_error: None,
        };
        let mut stack: Vec<StackItem> = Vec::new();
        let mut ip = start;
        loop {
            if ip >= commands_len {
                return Err(CompiledEvalError::FellOffEnd { at: ip });
            }
            self.steps += 1;
            if self.steps > self.step_limit {
                return Err(CompiledEvalError::StepLimitExceeded {
                    limit: self.step_limit,
                });
            }
            match self.step(ip, &mut frame, &mut stack, depth) {
                Ok(Step::Next) => ip += 1,
                Ok(Step::Jump(target)) => ip = target,
                Ok(Step::Return(value)) => return Ok(value),
                Err(error) => {
                    if error.is_catchable() {
                        if let Some(handler) = frame.handlers.pop() {
                            stack.truncate(handler.stack_len);
                            frame.temps.truncate(handler.temps_len);
                            frame.last_error =
                                Some(CompiledValue::Error(error.to_string()));
                            ip = handler.ip;
                            continue;
                        }
                    }
                    return Err(error);
                }
            }
        }
    }

    fn step(
        &mut self,
        ip: usize,
        frame: &mut Frame,
        stack: &mut Vec<StackItem>,
        depth: usize,
    ) -> Result<Step, CompiledEvalError> {
        let cmd = self.module.commands[ip];
        let op = cmd.opcode;
        let arg = cmd.arg;
        match op {
            0 => { /* Nop */ }
            1 => { /* LineNum: debug source line */ }
            2 => {
                if arg < 0 || arg as usize >= self.globals.len() {
                    return Err(CompiledEvalError::BadGlobalIndex { at: ip, index: arg });
                }
                let slot = arg as usize;
                if matches!(self.globals[slot], CompiledValue::Undefined) {
                    let name = self.module.vars[slot].name.clone();
                    if let Some(host) = self.host.as_deref_mut() {
                        if let Some(value) = host.get_global(&name) {
                            self.globals[slot] = value;
                        }
                    }
                }
                stack.push(StackItem::Global(slot));
            }
            3 => {
                if arg < 0 || arg as usize >= frame.locals.len() {
                    return Err(CompiledEvalError::BadLocalIndex { at: ip, index: arg });
                }
                stack.push(StackItem::Local(arg as usize));
            }
            4 => {
                let value = self.const_value(arg, ip)?;
                stack.push(StackItem::Value(value));
            }
            5 => stack.push(StackItem::Value(frame.last_return.clone())),
            6 => stack.push(StackItem::Value(CompiledValue::Bool(false))),
            7 => stack.push(StackItem::Value(CompiledValue::Bool(true))),
            8 => stack.push(StackItem::Value(CompiledValue::Undefined)),
            9 => stack.push(StackItem::Value(CompiledValue::Null)),
            10 => stack.push(StackItem::Value(CompiledValue::Empty)),
            11 => return Err(self.unsupported(ip)),
            12 => {
                let receiver = pop_item(stack, ip)?;
                let name = self.const_string(arg, ip)?;
                stack.push(StackItem::Property {
                    receiver: Box::new(receiver),
                    name,
                });
            }
            13 => {
                let index = self.pop_value(stack, frame, ip)?;
                let receiver = pop_item(stack, ip)?;
                stack.push(StackItem::Index {
                    receiver: Box::new(receiver),
                    index,
                });
            }
            14 => {
                let value = self.pop_value(stack, frame, ip)?;
                let items = self.iterate_items(&value, ip)?;
                stack.push(StackItem::Value(CompiledValue::Iterator(IteratorRef::new(
                    items,
                ))));
            }
            15 => {
                let item = pop_item(stack, ip)?;
                let iterator = match &item {
                    StackItem::Value(CompiledValue::Iterator(it)) => it.clone(),
                    other => match self.resolve_item(other.clone(), frame, ip)? {
                        CompiledValue::Iterator(it) => it,
                        other => {
                            return Err(CompiledEvalError::TypeError {
                                at: ip,
                                op: "Next",
                                detail: format!(
                                    "expected iterator, got {}",
                                    other.type_name()
                                ),
                            })
                        }
                    },
                };
                match iterator.next() {
                    Some(value) => {
                        if !matches!(&item, StackItem::Value(_)) {
                            self.store_item(item, value, frame, ip)?;
                        }
                        stack.push(StackItem::Value(CompiledValue::Bool(true)));
                    }
                    None => stack.push(StackItem::Value(CompiledValue::Bool(false))),
                }
            }
            16 => {
                let value = self.pop_value(stack, frame, ip)?;
                let target = pop_item(stack, ip)?;
                self.store_item(target, value, frame, ip)?;
            }
            17 => {
                frame.result = self.pop_value(stack, frame, ip)?;
            }
            18 => {
                if arg < 0 {
                    return Err(CompiledEvalError::TypeError {
                        at: ip,
                        op: "ArgNum",
                        detail: format!("negative argument count {}", arg),
                    });
                }
                frame.pending_args = Some(arg as usize);
            }
            19 => {
                let args = self.take_args(frame, stack, ip)?;
                if arg < 0 || arg as usize >= self.module.procs.len() {
                    return Err(CompiledEvalError::BadProcedureIndex { at: ip, index: arg });
                }
                let target = &self.module.procs[arg as usize];
                if target.is_external() {
                    let name = target.name.clone();
                    let result = self.call_external(&name, &args, frame, ip)?;
                    frame.last_return = result;
                } else {
                    let result = self.run_proc(arg as usize, &args, depth + 1)?;
                    frame.last_return = result;
                }
            }
            20 | 21 => {
                let args = self.take_args(frame, stack, ip)?;
                let receiver = pop_item(stack, ip)?;
                let name = self.const_string(arg, ip)?;
                let want_result = op == 21;
                let result =
                    self.invoke_method(receiver, &name, &args, want_result, ip, frame)?;
                frame.last_return = result.unwrap_or(CompiledValue::Undefined);
            }
            22 => return Ok(Step::Return(frame.result.clone())),
            23 => {
                let value = self.pop_value(stack, frame, ip)?;
                let n = expect_number(&value, ip, "Minus")?;
                stack.push(StackItem::Value(CompiledValue::Number(-n)));
            }
            24..=28 => {
                let rhs = self.pop_value(stack, frame, ip)?;
                let lhs = self.pop_value(stack, frame, ip)?;
                let value = eval_arith(op, lhs, rhs, ip)?;
                stack.push(StackItem::Value(value));
            }
            29 => {
                let value = self.pop_value(stack, frame, ip)?;
                let b = expect_bool(&value, ip, "Not")?;
                stack.push(StackItem::Value(CompiledValue::Bool(!b)));
            }
            30 | 31 => {
                // And/Or short-circuit: the jump target is absolute; the
                // top value is kept on jump and consumed otherwise.
                let target = check_jump(ip, arg, self.module.commands.len())?;
                let value = self.pop_value(stack, frame, ip)?;
                let b = expect_bool(&value, ip, if op == 30 { "And" } else { "Or" })?;
                let jump = if op == 30 { !b } else { b };
                if jump {
                    stack.push(StackItem::Value(CompiledValue::Bool(b)));
                    return Ok(Step::Jump(target));
                }
            }
            32 => return Err(self.unsupported(ip)),
            33..=38 => {
                let rhs = self.pop_value(stack, frame, ip)?;
                let lhs = self.pop_value(stack, frame, ip)?;
                let result = eval_compare(op, &lhs, &rhs, ip)?;
                stack.push(StackItem::Value(CompiledValue::Bool(result)));
            }
            39 => return Ok(Step::Jump(check_jump(ip, arg, self.module.commands.len())?)),
            40 | 41 => {
                let target = check_jump(ip, arg, self.module.commands.len())?;
                let value = self.pop_value(stack, frame, ip)?;
                let b = expect_bool(&value, ip, if op == 40 { "JmpFalse" } else { "JmpTrue" })?;
                let jump = if op == 40 { !b } else { b };
                if jump {
                    return Ok(Step::Jump(target));
                }
            }
            42 => return Ok(Step::Jump(check_jump(ip, arg, self.module.commands.len())?)),
            43 => {
                let item = pop_item(stack, ip)?;
                let value = self.resolve_item(item.clone(), frame, ip)?;
                let n = expect_number(&value, ip, "Inc")?;
                self.store_item(item, CompiledValue::Number(n + 1.0), frame, ip)?;
            }
            44 => {
                let target = check_jump(ip, arg, self.module.commands.len())?;
                frame.handlers.push(Handler {
                    ip: target,
                    stack_len: stack.len(),
                    temps_len: frame.temps.len(),
                });
            }
            45 => {
                if arg < 0 {
                    return Err(CompiledEvalError::InvalidOperation {
                        at: ip,
                        op: "BlckEnd",
                        detail: format!("negative block count {}", arg),
                    });
                }
                for _ in 0..arg {
                    frame.handlers.pop();
                }
                return Ok(Step::Return(frame.result.clone()));
            }
            46 => {
                frame.handlers.pop();
            }
            47 => {
                let value = self.pop_value(stack, frame, ip)?;
                frame.last_error = Some(value.clone());
                if let Some(handler) = frame.handlers.pop() {
                    stack.truncate(handler.stack_len);
                    frame.temps.truncate(handler.temps_len);
                    return Ok(Step::Jump(handler.ip));
                }
                return Err(CompiledEvalError::Raised { value });
            }
            48 => {
                // Allocate temporary slot(s); the value is stored later via
                // `LdTmp` used as an assignment target.
                if arg < 0 {
                    return Err(CompiledEvalError::InvalidOperation {
                        at: ip,
                        op: "PutTmp",
                        detail: format!("negative temporary index {}", arg),
                    });
                }
                let slot = arg as usize;
                if frame.temps.len() <= slot {
                    frame.temps.resize(slot + 1, CompiledValue::Undefined);
                }
            }
            49 => {
                if arg < 0 {
                    return Err(CompiledEvalError::InvalidOperation {
                        at: ip,
                        op: "LdTmp",
                        detail: format!("negative temporary index {}", arg),
                    });
                }
                let slot = arg as usize;
                if frame.temps.len() <= slot {
                    frame.temps.resize(slot + 1, CompiledValue::Undefined);
                }
                stack.push(StackItem::Temp(slot));
            }
            50 => {
                if arg < 0 {
                    return Err(CompiledEvalError::InvalidOperation {
                        at: ip,
                        op: "PopTmp",
                        detail: format!("negative temporary count {}", arg),
                    });
                }
                if arg == 0 {
                    frame.temps.clear();
                } else {
                    let keep = frame.temps.len().saturating_sub(arg as usize);
                    frame.temps.truncate(keep);
                }
            }
            51 => {
                let args = self.take_args(frame, stack, ip)?;
                let class = self.const_string(arg, ip)?;
                let value = self.construct(&class, &args, ip)?;
                stack.push(StackItem::Value(value));
            }
            52 => return Err(self.unsupported(ip)),
            53..=110 | 111..=122 | 128 => {
                self.builtin_opcode(op, frame, stack, ip)?;
            }
            _ => return Err(self.unsupported(ip)),
        }
        Ok(Step::Next)
    }

    fn unsupported(&self, ip: usize) -> CompiledEvalError {
        let cmd = self.module.commands[ip];
        CompiledEvalError::UnsupportedOpcode {
            opcode: cmd.opcode,
            mnemonic: cmd.mnemonic(),
            at: ip,
        }
    }

    fn const_value(
        &self,
        index: i64,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        if index < 0 {
            return Err(CompiledEvalError::BadConstIndex { at: ip, index });
        }
        let constant = self
            .module
            .consts
            .get(index as usize)
            .ok_or(CompiledEvalError::BadConstIndex { at: ip, index })?;
        CompiledValue::from_const(constant)
    }

    fn const_string(&self, index: i64, ip: usize) -> Result<String, CompiledEvalError> {
        if index < 0 {
            return Err(CompiledEvalError::BadConstIndex { at: ip, index });
        }
        self.module
            .consts
            .get(index as usize)
            .and_then(|c| c.as_str())
            .map(str::to_string)
            .ok_or(CompiledEvalError::BadConstIndex { at: ip, index })
    }

    fn take_args(
        &mut self,
        frame: &mut Frame,
        stack: &mut Vec<StackItem>,
        ip: usize,
    ) -> Result<Vec<CompiledValue>, CompiledEvalError> {
        let count = frame
            .pending_args
            .take()
            .ok_or(CompiledEvalError::MissingArgNum { at: ip })?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            args.push(self.pop_value(stack, frame, ip)?);
        }
        args.reverse();
        Ok(args)
    }

    fn pop_value(
        &mut self,
        stack: &mut Vec<StackItem>,
        frame: &Frame,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        let item = pop_item(stack, ip)?;
        self.resolve_item(item, frame, ip)
    }

    fn resolve_item(
        &mut self,
        item: StackItem,
        frame: &Frame,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        match item {
            StackItem::Value(value) => Ok(value),
            StackItem::Local(slot) => Ok(frame
                .locals
                .get(slot)
                .cloned()
                .unwrap_or(CompiledValue::Undefined)),
            StackItem::Global(slot) => Ok(self
                .globals
                .get(slot)
                .cloned()
                .unwrap_or(CompiledValue::Undefined)),
            StackItem::Temp(slot) => Ok(frame
                .temps
                .get(slot)
                .cloned()
                .unwrap_or(CompiledValue::Undefined)),
            StackItem::Property { receiver, name } => {
                let receiver = self.resolve_item(*receiver, frame, ip)?;
                self.read_property(&receiver, &name, ip)
            }
            StackItem::Index { receiver, index } => {
                let receiver = self.resolve_item(*receiver, frame, ip)?;
                self.read_index(&receiver, &index, ip)
            }
        }
    }

    fn store_item(
        &mut self,
        item: StackItem,
        value: CompiledValue,
        frame: &mut Frame,
        ip: usize,
    ) -> Result<(), CompiledEvalError> {
        match item {
            StackItem::Value(_) => Err(CompiledEvalError::InvalidAssignTarget { at: ip }),
            StackItem::Local(slot) => {
                if slot >= frame.locals.len() {
                    return Err(CompiledEvalError::BadLocalIndex {
                        at: ip,
                        index: slot as i64,
                    });
                }
                frame.locals[slot] = value;
                Ok(())
            }
            StackItem::Global(slot) => {
                if slot >= self.globals.len() {
                    return Err(CompiledEvalError::BadGlobalIndex {
                        at: ip,
                        index: slot as i64,
                    });
                }
                self.globals[slot] = value;
                Ok(())
            }
            StackItem::Temp(slot) => {
                if slot >= frame.temps.len() {
                    frame.temps.resize(slot + 1, CompiledValue::Undefined);
                }
                frame.temps[slot] = value;
                Ok(())
            }
            StackItem::Property { receiver, name } => {
                let receiver_item = *receiver;
                let base = self.resolve_item(receiver_item.clone(), frame, ip)?;
                if let Some(updated) = self.write_property(&base, &name, value, ip)? {
                    self.store_item(receiver_item, updated, frame, ip)?;
                }
                Ok(())
            }
            StackItem::Index { receiver, index } => {
                let receiver_item = *receiver;
                let base = self.resolve_item(receiver_item.clone(), frame, ip)?;
                if let Some(updated) = self.write_index(&base, &index, value, ip)? {
                    self.store_item(receiver_item, updated, frame, ip)?;
                }
                Ok(())
            }
        }
    }

    fn read_property(
        &mut self,
        receiver: &CompiledValue,
        name: &str,
        _ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        match receiver {
            CompiledValue::KeyValue(key, value) => {
                if crate::meta::eq_ignore_case(name, "Ключ") || crate::meta::eq_ignore_case(name, "Key") {
                    return Ok((**key).clone());
                }
                if crate::meta::eq_ignore_case(name, "Значение")
                    || crate::meta::eq_ignore_case(name, "Value")
                {
                    return Ok((**value).clone());
                }
            }
            CompiledValue::Structure(fields) => {
                if let Some((_, value)) = fields
                    .iter()
                    .find(|(field, _)| crate::meta::eq_ignore_case(field, name))
                {
                    return Ok(value.clone());
                }
            }
            CompiledValue::Map(entries) => {
                let key = CompiledValue::String(name.to_string());
                if let Some((_, value)) = entries.iter().find(|(k, _)| *k == key) {
                    return Ok(value.clone());
                }
            }
            CompiledValue::Type(type_name) => {
                if crate::meta::eq_ignore_case(name, "Имя") {
                    return Ok(CompiledValue::String(type_name.clone()));
                }
            }
            CompiledValue::Error(message) => {
                if crate::meta::eq_ignore_case(name, "Описание") {
                    return Ok(CompiledValue::String(message.clone()));
                }
            }
            _ => {}
        }
        if let Some(host) = self.host.as_deref_mut() {
            if let Some(value) = host.get_property(receiver, name)? {
                return Ok(value);
            }
        }
        Err(CompiledEvalError::HostUnavailable {
            operation: format!("property {}.{}", receiver.type_name(), name),
        })
    }

    fn write_property(
        &mut self,
        receiver: &CompiledValue,
        name: &str,
        value: CompiledValue,
        ip: usize,
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let _ = ip;
        match receiver {
            CompiledValue::Structure(fields) => {
                let mut fields = fields.clone();
                if let Some((_, slot)) = fields
                    .iter_mut()
                    .find(|(field, _)| crate::meta::eq_ignore_case(field, name))
                {
                    *slot = value;
                } else {
                    fields.push((name.to_string(), value));
                }
                return Ok(Some(CompiledValue::Structure(fields)));
            }
            CompiledValue::Map(entries) => {
                let mut entries = entries.clone();
                let key = CompiledValue::String(name.to_string());
                if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| *k == key) {
                    *slot = value;
                } else {
                    entries.push((key, value));
                }
                return Ok(Some(CompiledValue::Map(entries)));
            }
            _ => {}
        }
        if let Some(host) = self.host.as_deref_mut() {
            if host.set_property(receiver, name, value)? {
                return Ok(None);
            }
        }
        Err(CompiledEvalError::HostUnavailable {
            operation: format!("assignment to {}.{}", receiver.type_name(), name),
        })
    }

    fn read_index(
        &mut self,
        receiver: &CompiledValue,
        index: &CompiledValue,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        match (receiver, index) {
            (CompiledValue::Array(items), CompiledValue::Number(n)) => {
                let position = *n as i64;
                if position < 0 || position as usize >= items.len() {
                    return Err(CompiledEvalError::IndexOutOfRange {
                        at: ip,
                        index: position,
                        len: items.len(),
                    });
                }
                return Ok(items[position as usize].clone());
            }
            (CompiledValue::Map(entries), key) => {
                if let Some((_, value)) = entries.iter().find(|(k, _)| k == key) {
                    return Ok(value.clone());
                }
                return Ok(CompiledValue::Undefined);
            }
            (CompiledValue::Structure(fields), CompiledValue::String(key)) => {
                if let Some((_, value)) = fields
                    .iter()
                    .find(|(field, _)| crate::meta::eq_ignore_case(field, key))
                {
                    return Ok(value.clone());
                }
                return Ok(CompiledValue::Undefined);
            }
            _ => {}
        }
        if let Some(host) = self.host.as_deref_mut() {
            if let Some(value) = host.get_index(receiver, index)? {
                return Ok(value);
            }
        }
        Err(CompiledEvalError::HostUnavailable {
            operation: format!("index {}[{}]", receiver.type_name(), index.type_name()),
        })
    }

    fn write_index(
        &mut self,
        receiver: &CompiledValue,
        index: &CompiledValue,
        value: CompiledValue,
        ip: usize,
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        match (receiver, index) {
            (CompiledValue::Array(items), CompiledValue::Number(n)) => {
                let position = *n as i64;
                if position < 0 || position as usize >= items.len() {
                    return Err(CompiledEvalError::IndexOutOfRange {
                        at: ip,
                        index: position,
                        len: items.len(),
                    });
                }
                let mut items = items.clone();
                items[position as usize] = value;
                return Ok(Some(CompiledValue::Array(items)));
            }
            (CompiledValue::Map(entries), key) => {
                let mut entries = entries.clone();
                if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
                    *slot = value;
                } else {
                    entries.push((key.clone(), value));
                }
                return Ok(Some(CompiledValue::Map(entries)));
            }
            (CompiledValue::Structure(fields), CompiledValue::String(key)) => {
                let mut fields = fields.clone();
                if let Some((_, slot)) = fields
                    .iter_mut()
                    .find(|(field, _)| crate::meta::eq_ignore_case(field, key))
                {
                    *slot = value;
                } else {
                    fields.push((key.clone(), value));
                }
                return Ok(Some(CompiledValue::Structure(fields)));
            }
            _ => {}
        }
        if let Some(host) = self.host.as_deref_mut() {
            if host.set_index(receiver, index, value)? {
                return Ok(None);
            }
        }
        Err(CompiledEvalError::HostUnavailable {
            operation: format!("assignment to {}[{}]", receiver.type_name(), index.type_name()),
        })
    }

    fn invoke_method(
        &mut self,
        receiver_item: StackItem,
        name: &str,
        args: &[CompiledValue],
        want_result: bool,
        ip: usize,
        frame: &mut Frame,
    ) -> Result<Option<CompiledValue>, CompiledEvalError> {
        let mut receiver = self.resolve_item(receiver_item.clone(), frame, ip)?;
        if let Some(result) = native_method(&mut receiver, name, args, ip) {
            let result = result?;
            self.store_item(receiver_item, receiver, frame, ip)?;
            return Ok(if want_result { Some(result) } else { None });
        }
        if let Some(host) = self.host.as_deref_mut() {
            if let Some(result) = host.call_method(&receiver, name, args)? {
                return Ok(if want_result { Some(result) } else { None });
            }
        }
        Err(CompiledEvalError::UnsupportedMethod {
            method: name.to_string(),
        })
    }

    fn iterate_items(
        &mut self,
        value: &CompiledValue,
        ip: usize,
    ) -> Result<Vec<CompiledValue>, CompiledEvalError> {
        match value {
            CompiledValue::Array(items) => Ok(items.clone()),
            CompiledValue::Map(entries) => Ok(entries
                .iter()
                .map(|(key, value)| {
                    CompiledValue::KeyValue(Box::new(key.clone()), Box::new(value.clone()))
                })
                .collect()),
            CompiledValue::Structure(fields) => Ok(fields
                .iter()
                .map(|(key, value)| {
                    CompiledValue::KeyValue(
                        Box::new(CompiledValue::String(key.clone())),
                        Box::new(value.clone()),
                    )
                })
                .collect()),
            _ => {
                if let Some(host) = self.host.as_deref_mut() {
                    if let Some(items) = host.iterate(value)? {
                        return Ok(items);
                    }
                }
                Err(CompiledEvalError::TypeError {
                    at: ip,
                    op: "Iter",
                    detail: format!("{} is not iterable", value.type_name()),
                })
            }
        }
    }

    fn call_external(
        &mut self,
        name: &str,
        args: &[CompiledValue],
        frame: &Frame,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        if let Some(host) = self.host.as_deref_mut() {
            if let Some(value) = host.call_function(name, args)? {
                return Ok(value);
            }
        }
        if crate::meta::eq_ignore_case(name, "ОписаниеОшибки") {
            return Ok(CompiledValue::String(match &frame.last_error {
                Some(error) => error.display_1c(),
                None => String::new(),
            }));
        }
        if crate::meta::eq_ignore_case(name, "ИнформацияОбОшибке") {
            return Ok(frame.last_error.clone().unwrap_or(CompiledValue::Undefined));
        }
        match call_builtin_function(name, args, ip) {
            Some(result) => result,
            None => Err(CompiledEvalError::UnsupportedRoutine {
                name: name.to_string(),
            }),
        }
    }

    fn construct(
        &mut self,
        class: &str,
        args: &[CompiledValue],
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        if crate::meta::eq_ignore_case(class, "Массив") {
            if args.is_empty() {
                return Ok(CompiledValue::Array(Vec::new()));
            }
            if let Some(CompiledValue::Number(n)) = args.first() {
                if args.len() == 1 && *n >= 0.0 && n.fract() == 0.0 {
                    return Ok(CompiledValue::Array(vec![
                        CompiledValue::Undefined;
                        *n as usize
                    ]));
                }
            }
            return Err(CompiledEvalError::UnsupportedBuiltin {
                name: format!("Массив({} args)", args.len()),
            });
        }
        if crate::meta::eq_ignore_case(class, "Соответствие") {
            if args.is_empty() {
                return Ok(CompiledValue::Map(Vec::new()));
            }
        }
        if crate::meta::eq_ignore_case(class, "Структура") {
            if args.is_empty() {
                return Ok(CompiledValue::Structure(Vec::new()));
            }
            if let Some(first) = args.first() {
                if args.len() == 1 {
                    let fields = match first {
                        CompiledValue::Structure(fields) => fields.clone(),
                        CompiledValue::Map(entries) => entries
                            .iter()
                            .map(|(k, v)| (k.display_1c(), v.clone()))
                            .collect(),
                        _ => {
                            return Err(CompiledEvalError::UnsupportedBuiltin {
                                name: format!("Структура({})", first.type_name()),
                            })
                        }
                    };
                    return Ok(CompiledValue::Structure(fields));
                }
            }
        }
        if crate::meta::eq_ignore_case(class, "КлючИЗначение") && args.len() == 2 {
            return Ok(CompiledValue::KeyValue(
                Box::new(args[0].clone()),
                Box::new(args[1].clone()),
            ));
        }
        if let Some(host) = self.host.as_deref_mut() {
            if let Some(value) = host.new_object(class, args)? {
                return Ok(value);
            }
        }
        let _ = ip;
        Err(CompiledEvalError::UnsupportedBuiltin {
            name: class.to_string(),
        })
    }

    fn builtin_opcode(
        &mut self,
        op: u32,
        frame: &mut Frame,
        stack: &mut Vec<StackItem>,
        ip: usize,
    ) -> Result<(), CompiledEvalError> {
        let value = match op {
            53..=65 | 71 | 100..=102 | 105 => self.string_builtin(op, frame, stack, ip)?,
            66..=70 => self.numeric_builtin(op, frame, stack, ip)?,
            72..=99 => self.date_builtin(op, frame, stack, ip)?,
            103 | 104 => {
                let rhs = self.pop_value(stack, frame, ip)?;
                let lhs = self.pop_value(stack, frame, ip)?;
                min_max(op == 104, lhs, rhs, ip)?
            }
            106 => {
                let text = match &frame.last_error {
                    Some(error) => error.display_1c(),
                    None => String::new(),
                };
                CompiledValue::String(text)
            }
            107 => {
                let arg = self.pop_value(stack, frame, ip)?;
                CompiledValue::Type(arg.type_name().to_string())
            }
            108 => {
                let arg = self.pop_value(stack, frame, ip)?;
                match arg {
                    CompiledValue::String(name) => CompiledValue::Type(name),
                    CompiledValue::Type(name) => CompiledValue::Type(name),
                    other => {
                        return Err(CompiledEvalError::TypeError {
                            at: ip,
                            op: "Тип",
                            detail: format!("expected String, got {}", other.type_name()),
                        })
                    }
                }
            }
            109 => {
                return Err(CompiledEvalError::UnsupportedBuiltin {
                    name: "Вычислить".to_string(),
                })
            }
            110 => {
                let format_value = self.pop_value(stack, frame, ip)?;
                let value = self.pop_value(stack, frame, ip)?;
                let format = match format_value {
                    CompiledValue::String(s) => s,
                    other => {
                        return Err(CompiledEvalError::TypeError {
                            at: ip,
                            op: "Формат",
                            detail: format!("expected String format, got {}", other.type_name()),
                        })
                    }
                };
                format_1c(&value, &format, ip)?
            }
            111 => {
                let args = self.take_args(frame, stack, ip)?;
                let type_value = self.pop_value(stack, frame, ip)?;
                let class = match type_value {
                    CompiledValue::Type(name) => name,
                    CompiledValue::String(name) => name,
                    other => other.display_1c(),
                };
                self.construct(&class, &args, ip)?
            }
            112..=122 => {
                let (arity, name) = match op {
                    119 => (2, "Pow"),
                    _ => (1, opcode_name(op).unwrap_or("math")),
                };
                let mut args = Vec::with_capacity(arity);
                for _ in 0..arity {
                    args.push(self.pop_value(stack, frame, ip)?);
                }
                args.reverse();
                math_builtin(op, &args, ip).map_err(|detail| CompiledEvalError::TypeError {
                    at: ip,
                    op: name,
                    detail,
                })?
            }
            128 => frame.last_error.clone().unwrap_or(CompiledValue::Undefined),
            _ => return Err(self.unsupported(ip)),
        };
        stack.push(StackItem::Value(value));
        Ok(())
    }

    fn string_builtin(
        &mut self,
        op: u32,
        frame: &mut Frame,
        stack: &mut Vec<StackItem>,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        let take = |vm: &mut Self, stack: &mut Vec<StackItem>, frame: &mut Frame| {
            vm.pop_value(stack, frame, ip)
        };
        match op {
            53 => {
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "СтрДлина")?;
                Ok(CompiledValue::Number(text.chars().count() as f64))
            }
            54 => {
                let s = take(self, stack, frame)?;
                Ok(CompiledValue::String(string_arg(&s, ip, "СокрЛ")?.trim_start().to_string()))
            }
            55 => {
                let s = take(self, stack, frame)?;
                Ok(CompiledValue::String(string_arg(&s, ip, "СокрП")?.trim_end().to_string()))
            }
            56 => {
                let s = take(self, stack, frame)?;
                Ok(CompiledValue::String(string_arg(&s, ip, "СокрЛП")?.trim().to_string()))
            }
            57 | 58 => {
                let count = take(self, stack, frame)?;
                let s = take(self, stack, frame)?;
                let op_name = if op == 57 { "Лев" } else { "Прав" };
                let text = string_arg(&s, ip, op_name)?;
                let chars: Vec<char> = text.chars().collect();
                let n = int_arg(&count, ip, op_name)?.max(0) as usize;
                let result = if op == 57 {
                    chars.iter().take(n).collect::<String>()
                } else {
                    let start = chars.len().saturating_sub(n);
                    chars[start..].iter().collect::<String>()
                };
                Ok(CompiledValue::String(result))
            }
            59 => {
                let length = take(self, stack, frame)?;
                let start = take(self, stack, frame)?;
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "Сред")?;
                let start = (int_arg(&start, ip, "Сред")? - 1).max(0) as usize;
                let length = int_arg(&length, ip, "Сред")?.max(0) as usize;
                Ok(CompiledValue::String(
                    text.chars().skip(start).take(length).collect(),
                ))
            }
            60 => {
                let needle = take(self, stack, frame)?;
                let haystack = take(self, stack, frame)?;
                let hay = string_arg(&haystack, ip, "Найти")?;
                let needle = string_arg(&needle, ip, "Найти")?;
                let position = hay.find(needle).map(|byte| hay[..byte].chars().count() + 1).unwrap_or(0);
                Ok(CompiledValue::Number(position as f64))
            }
            61 | 62 => {
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, if op == 61 { "Врег" } else { "Нрег" })?;
                Ok(CompiledValue::String(if op == 61 {
                    text.to_uppercase()
                } else {
                    text.to_lowercase()
                }))
            }
            63 => {
                let code = take(self, stack, frame)?;
                let code = int_arg(&code, ip, "Символ")?;
                let ch = u32::try_from(code)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| CompiledEvalError::TypeError {
                        at: ip,
                        op: "Символ",
                        detail: format!("invalid character code {}", code),
                    })?;
                Ok(CompiledValue::String(ch.to_string()))
            }
            64 => {
                let position = if stack.len() > 1 { Some(take(self, stack, frame)?) } else { None };
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "КодСимвола")?;
                let pos = match position {
                    Some(v) => int_arg(&v, ip, "КодСимвола")?.max(1) as usize,
                    None => 1,
                };
                let code = text.chars().nth(pos - 1).map(|c| c as i64).unwrap_or(0);
                Ok(CompiledValue::Number(code as f64))
            }
            65 => {
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "ПустаяСтрока")?;
                Ok(CompiledValue::Bool(text.trim().is_empty()))
            }
            71 => {
                let s = take(self, stack, frame)?;
                Ok(CompiledValue::String(s.display_1c()))
            }
            100 => {
                let to = take(self, stack, frame)?;
                let from = take(self, stack, frame)?;
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "СтрЗаменить")?;
                let from = string_arg(&from, ip, "СтрЗаменить")?;
                let to = string_arg(&to, ip, "СтрЗаменить")?;
                Ok(CompiledValue::String(text.replace(from, to)))
            }
            101 => {
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "СтрЧислоСтрок")?;
                Ok(CompiledValue::Number(text.lines().count() as f64))
            }
            102 => {
                let line = take(self, stack, frame)?;
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "СтрПолучитьСтроку")?;
                let n = int_arg(&line, ip, "СтрПолучитьСтроку")?;
                if n < 1 {
                    return Ok(CompiledValue::String(String::new()));
                }
                Ok(CompiledValue::String(
                    text.lines().nth((n - 1) as usize).unwrap_or("").to_string(),
                ))
            }
            105 => {
                let needle = take(self, stack, frame)?;
                let s = take(self, stack, frame)?;
                let text = string_arg(&s, ip, "СтрЧислоВхождений")?;
                let needle = string_arg(&needle, ip, "СтрЧислоВхождений")?;
                let count = if needle.is_empty() { 0 } else { text.matches(needle).count() };
                Ok(CompiledValue::Number(count as f64))
            }
            _ => Err(self.unsupported(ip)),
        }
    }

    fn numeric_builtin(
        &mut self,
        op: u32,
        frame: &Frame,
        stack: &mut Vec<StackItem>,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        match op {
            66 => {
                let v = self.pop_value(stack, frame, ip)?;
                let n = expect_number(&v, ip, "Цел")?;
                Ok(CompiledValue::Number(n.trunc()))
            }
            67 => {
                let v = self.pop_value(stack, frame, ip)?;
                let n = expect_number(&v, ip, "Окр")?;
                Ok(CompiledValue::Number(n.round()))
            }
            68 => {
                let digits = self.pop_value(stack, frame, ip)?;
                let v = self.pop_value(stack, frame, ip)?;
                let n = expect_number(&v, ip, "Окр")?;
                let d = int_arg(&digits, ip, "Окр")?;
                let factor = 10f64.powi(d.clamp(-15, 15) as i32);
                Ok(CompiledValue::Number((n * factor).round() / factor))
            }
            69 => {
                let v = self.pop_value(stack, frame, ip)?;
                Ok(CompiledValue::Bool(v.to_bool()))
            }
            70 => {
                let v = self.pop_value(stack, frame, ip)?;
                let n = match &v {
                    CompiledValue::Number(n) => *n,
                    CompiledValue::String(s) => s
                        .trim()
                        .replace(',', ".")
                        .parse::<f64>()
                        .map_err(|_| CompiledEvalError::TypeError {
                            at: ip,
                            op: "Число",
                            detail: format!("cannot parse {:?} as a number", s),
                        })?,
                    CompiledValue::Bool(b) => {
                        if *b {
                            1.0
                        } else {
                            0.0
                        }
                    }
                    other => {
                        return Err(CompiledEvalError::TypeError {
                            at: ip,
                            op: "Число",
                            detail: format!("cannot convert {}", other.type_name()),
                        })
                    }
                };
                Ok(CompiledValue::Number(n))
            }
            _ => Err(self.unsupported(ip)),
        }
    }

    fn date_builtin(
        &mut self,
        op: u32,
        frame: &Frame,
        stack: &mut Vec<StackItem>,
        ip: usize,
    ) -> Result<CompiledValue, CompiledEvalError> {
        let pop = |vm: &mut Self, stack: &mut Vec<StackItem>| {
            vm.pop_value(stack, frame, ip)
        };
        match op {
            72 => {
                let v = pop(self, stack)?;
                match v {
                    CompiledValue::Date(d) => Ok(CompiledValue::Date(d)),
                    CompiledValue::Number(n) => Ok(CompiledValue::Date(n as i64)),
                    CompiledValue::String(s) => Ok(CompiledValue::Date(parse_date_string(&s, ip)?)),
                    other => Err(CompiledEvalError::TypeError {
                        at: ip,
                        op: "Дата",
                        detail: format!("cannot convert {}", other.type_name()),
                    }),
                }
            }
            73 => {
                let day = pop(self, stack)?;
                let month = pop(self, stack)?;
                let year = pop(self, stack)?;
                Ok(CompiledValue::Date(make_date(
                    int_arg(&year, ip, "Дата")?,
                    int_arg(&month, ip, "Дата")?,
                    int_arg(&day, ip, "Дата")?,
                    0,
                    0,
                    0,
                    ip,
                )?))
            }
            74 => {
                let second = pop(self, stack)?;
                let minute = pop(self, stack)?;
                let hour = pop(self, stack)?;
                let day = pop(self, stack)?;
                let month = pop(self, stack)?;
                let year = pop(self, stack)?;
                Ok(CompiledValue::Date(make_date(
                    int_arg(&year, ip, "Дата")?,
                    int_arg(&month, ip, "Дата")?,
                    int_arg(&day, ip, "Дата")?,
                    int_arg(&hour, ip, "Дата")?,
                    int_arg(&minute, ip, "Дата")?,
                    int_arg(&second, ip, "Дата")?,
                    ip,
                )?))
            }
            75 => {
                let months = pop(self, stack)?;
                let date = pop(self, stack)?;
                Ok(CompiledValue::Date(add_months(
                    date_arg(&date, ip, "ДобавитьМесяц")?,
                    int_arg(&months, ip, "ДобавитьМесяц")?,
                )))
            }
            76..=81 => {
                let date = pop(self, stack)?;
                let date = date_arg(&date, ip, "НачалоКонецПериода")?;
                let (y, m, _, _, _, _) = date_parts(date);
                let result = match op {
                    76 => join_date(y, m, 1, 0, 0, 0),
                    77 => join_date(y, m, days_in_month(y, m), 23, 59, 59),
                    78 => join_date(y, ((m - 1) / 3) * 3 + 1, 1, 0, 0, 0),
                    79 => {
                        let qm = ((m - 1) / 3) * 3 + 3;
                        join_date(y, qm, days_in_month(y, qm), 23, 59, 59)
                    }
                    80 => join_date(y, 1, 1, 0, 0, 0),
                    _ => join_date(y, 12, 31, 23, 59, 59),
                };
                Ok(CompiledValue::Date(result))
            }
            82..=90 => {
                let date = pop(self, stack)?;
                let date = date_arg(&date, ip, "КомпонентДаты")?;
                let (y, m, d, h, mi, s) = date_parts(date);
                let number = match op {
                    82 => y,
                    83 => m,
                    84 => d,
                    85 => h,
                    86 => mi,
                    87 => s,
                    88 => day_of_year(y, m, d),
                    89 => iso_week(y, m, d).1,
                    _ => ((days_from_civil(y, m, d) + 3).rem_euclid(7)) + 1,
                };
                Ok(CompiledValue::Number(number as f64))
            }
            91 | 92 => {
                let date = pop(self, stack)?;
                let date = date_arg(&date, ip, "Неделя")?;
                let (y, m, d, _, _, _) = date_parts(date);
                let days = days_from_civil(y, m, d);
                let dow = (days + 3).rem_euclid(7);
                let monday = days - dow;
                if op == 91 {
                    let (y, m, d) = civil_from_days(monday);
                    Ok(CompiledValue::Date(join_date(y, m, d, 0, 0, 0)))
                } else {
                    let (y, m, d) = civil_from_days(monday + 6);
                    Ok(CompiledValue::Date(join_date(y, m, d, 23, 59, 59)))
                }
            }
            93..=98 => {
                let date = pop(self, stack)?;
                let date = date_arg(&date, ip, "ГраницаПериода")?;
                let (y, m, d, h, mi, _) = date_parts(date);
                let result = match op {
                    93 => join_date(y, m, d, 0, 0, 0),
                    94 => join_date(y, m, d, 23, 59, 59),
                    95 => join_date(y, m, d, h, 0, 0),
                    96 => join_date(y, m, d, h, 59, 59),
                    97 => join_date(y, m, d, h, mi, 0),
                    _ => join_date(y, m, d, h, mi, 59),
                };
                Ok(CompiledValue::Date(result))
            }
            99 => Ok(CompiledValue::Date(current_date_1c())),
            _ => Err(self.unsupported(ip)),
        }
    }
}

fn pop_item(stack: &mut Vec<StackItem>, at: usize) -> Result<StackItem, CompiledEvalError> {
    stack.pop().ok_or(CompiledEvalError::StackUnderflow {
        at,
        need: 1,
        have: 0,
    })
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
            detail: format!("expected Boolean, got {}", other.type_name()),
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
            detail: format!("expected Number, got {}", other.type_name()),
        }),
    }
}

fn expect_string<'v>(
    value: &'v CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<&'v str, CompiledEvalError> {
    match value {
        CompiledValue::String(s) => Ok(s),
        other => Err(CompiledEvalError::TypeError {
            at,
            op,
            detail: format!("expected String, got {}", other.type_name()),
        }),
    }
}

fn string_arg<'v>(
    value: &'v CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<&'v str, CompiledEvalError> {
    expect_string(value, at, op)
}

fn int_arg(
    value: &CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<i64, CompiledEvalError> {
    let n = expect_number(value, at, op)?;
    if !n.is_finite() {
        return Err(CompiledEvalError::TypeError {
            at,
            op,
            detail: "expected a finite number".to_string(),
        });
    }
    Ok(n.trunc() as i64)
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
    if op == 24
        && (matches!(lhs, CompiledValue::String(_)) || matches!(rhs, CompiledValue::String(_)))
    {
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
    let equal = lhs == rhs;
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
                        detail: format!("cannot order {} and {}", lhs.type_name(), rhs.type_name()),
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

fn min_max(
    max: bool,
    lhs: CompiledValue,
    rhs: CompiledValue,
    at: usize,
) -> Result<CompiledValue, CompiledEvalError> {
    let op = if max { "Макс" } else { "Мин" };
    let lhs_cmp = match (&lhs, &rhs) {
        (CompiledValue::Number(a), CompiledValue::Number(b)) => a.partial_cmp(b),
        (CompiledValue::String(a), CompiledValue::String(b)) => Some(a.cmp(b)),
        (CompiledValue::Date(a), CompiledValue::Date(b)) => Some(a.cmp(b)),
        _ => {
            return Err(CompiledEvalError::TypeError {
                at,
                op,
                detail: format!("cannot compare {} and {}", lhs.type_name(), rhs.type_name()),
            });
        }
    };
    let ord = lhs_cmp.ok_or_else(|| CompiledEvalError::TypeError {
        at,
        op,
        detail: "NaN comparison".to_string(),
    })?;
    let take_lhs = if max { ord.is_ge() } else { ord.is_le() };
    Ok(if take_lhs { lhs } else { rhs })
}

fn math_builtin(op: u32, args: &[CompiledValue], at: usize) -> Result<CompiledValue, String> {
    let name = opcode_name(op).unwrap_or("math");
    let x = expect_number(&args[0], at, name).map_err(|e| e.to_string())?;
    let result = match op {
        112 => x.acos(),
        113 => x.asin(),
        114 => x.atan(),
        115 => x.cos(),
        116 => x.exp(),
        117 => x.ln(),
        118 => x.log10(),
        119 => x.powf(expect_number(&args[1], at, name).map_err(|e| e.to_string())?),
        120 => x.sin(),
        121 => x.sqrt(),
        _ => x.tan(),
    };
    Ok(CompiledValue::Number(result))
}

fn format_1c(
    value: &CompiledValue,
    format: &str,
    at: usize,
) -> Result<CompiledValue, CompiledEvalError> {
    if format.trim().is_empty() {
        return Ok(CompiledValue::String(value.display_1c()));
    }
    let mut digits: Option<usize> = None;
    let mut decimal_separator = ".".to_string();
    let mut group_separator: Option<String> = None;
    for part in format.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (key, raw) = part.split_once('=').ok_or_else(|| {
            CompiledEvalError::UnsupportedBuiltin {
                name: format!("Формат: {}", part),
            }
        })?;
        let key = key.trim().to_uppercase();
        let raw = raw.trim().trim_matches('"');
        match key.as_str() {
            "ЧДЦ" => {
                digits = Some(raw.parse().map_err(|_| CompiledEvalError::UnsupportedBuiltin {
                    name: format!("Формат: ЧДЦ={}", raw),
                })?)
            }
            "ЧРД" => decimal_separator = raw.to_string(),
            "ЧГР" => group_separator = Some(raw.to_string()),
            other => {
                return Err(CompiledEvalError::UnsupportedBuiltin {
                    name: format!("Формат: {}", other),
                })
            }
        }
    }
    let _ = at;
    match value {
        CompiledValue::Number(n) => {
            let digits = digits.unwrap_or(2);
            let mut text = format!("{:.*}", digits, n.abs());
            if let Some(separator) = group_separator.as_deref() {
                if !separator.is_empty() {
                    let (integer, fraction) = match text.split_once('.') {
                        Some((i, f)) => (i.to_string(), Some(f.to_string())),
                        None => (text.clone(), None),
                    };
                    let mut grouped = String::new();
                    for (i, ch) in integer.chars().rev().enumerate() {
                        if i > 0 && i % 3 == 0 {
                            grouped.push_str(separator);
                        }
                        grouped.push(ch);
                    }
                    let integer: String = grouped.chars().rev().collect();
                    text = match fraction {
                        Some(fraction) => format!("{}.{}", integer, fraction),
                        None => integer,
                    };
                }
            }
            text = text.replacen('.', &decimal_separator, 1);
            if *n < 0.0 {
                text = format!("-{}", text);
            }
            Ok(CompiledValue::String(text))
        }
        other => Err(CompiledEvalError::UnsupportedBuiltin {
            name: format!("Формат({})", other.type_name()),
        }),
    }
}

fn native_method(
    receiver: &mut CompiledValue,
    name: &str,
    args: &[CompiledValue],
    at: usize,
) -> Option<Result<CompiledValue, CompiledEvalError>> {
    let eq = |candidate: &str| crate::meta::eq_ignore_case(name, candidate);
    match receiver {
        CompiledValue::Array(items) => {
            if eq("Добавить") {
                if args.len() != 1 {
                    return Some(Err(arity("Добавить", 1, args.len())));
                }
                items.push(args[0].clone());
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Количество") {
                return Some(Ok(CompiledValue::Number(items.len() as f64)));
            }
            if eq("ВГраница") {
                return Some(Ok(CompiledValue::Number(items.len() as f64 - 1.0)));
            }
            if eq("Получить") || eq("Установить") || eq("Вставить") || eq("Удалить") {
                let index = match args.first() {
                    Some(CompiledValue::Number(n)) => *n as i64,
                    _ => {
                        return Some(Err(CompiledEvalError::TypeError {
                            at,
                            op: "метод Массив",
                            detail: "expected numeric index".to_string(),
                        }))
                    }
                };
                let len = items.len();
                let inserting = eq("Вставить");
                if index < 0 || index as usize > len || (!inserting && index as usize == len) {
                    return Some(Err(CompiledEvalError::IndexOutOfRange { at, index, len }));
                }
                let position = index as usize;
                if eq("Получить") {
                    return Some(Ok(items[position].clone()));
                }
                if eq("Удалить") {
                    let removed = items.remove(position);
                    return Some(Ok(removed));
                }
                if eq("Установить") {
                    if args.len() != 2 {
                        return Some(Err(arity("Установить", 2, args.len())));
                    }
                    items[position] = args[1].clone();
                    return Some(Ok(CompiledValue::Undefined));
                }
                if args.len() != 2 {
                    return Some(Err(arity("Вставить", 2, args.len())));
                }
                items.insert(position, args[1].clone());
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Очистить") {
                items.clear();
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Найти") {
                let index = args
                    .first()
                    .and_then(|needle| items.iter().position(|item| item == needle));
                return Some(Ok(match index {
                    Some(index) => CompiledValue::Number(index as f64),
                    None => CompiledValue::Undefined,
                }));
            }
            if eq("СКопировать") {
                return Some(Ok(CompiledValue::Array(items.clone())));
            }
            None
        }
        CompiledValue::Map(entries) => {
            if eq("Вставить") {
                if args.len() != 2 {
                    return Some(Err(arity("Вставить", 2, args.len())));
                }
                if let Some((_, value)) = entries.iter_mut().find(|(key, _)| *key == args[0]) {
                    *value = args[1].clone();
                } else {
                    entries.push((args[0].clone(), args[1].clone()));
                }
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Получить") {
                if args.len() != 1 {
                    return Some(Err(arity("Получить", 1, args.len())));
                }
                let value = entries
                    .iter()
                    .find(|(key, _)| *key == args[0])
                    .map(|(_, value)| value.clone())
                    .unwrap_or(CompiledValue::Undefined);
                return Some(Ok(value));
            }
            if eq("Количество") {
                return Some(Ok(CompiledValue::Number(entries.len() as f64)));
            }
            if eq("Удалить") {
                if args.len() != 1 {
                    return Some(Err(arity("Удалить", 1, args.len())));
                }
                if let Some(position) = entries.iter().position(|(key, _)| *key == args[0]) {
                    entries.remove(position);
                }
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Очистить") {
                entries.clear();
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Найти") {
                if args.len() != 1 {
                    return Some(Err(arity("Найти", 1, args.len())));
                }
                let found = entries
                    .iter()
                    .find(|(key, _)| *key == args[0])
                    .map(|(key, value)| {
                        CompiledValue::KeyValue(Box::new(key.clone()), Box::new(value.clone()))
                    })
                    .unwrap_or(CompiledValue::Undefined);
                return Some(Ok(found));
            }
            None
        }
        CompiledValue::Structure(fields) => {
            if eq("Вставить") || eq("Свойство") {
                if args.len() != 2 && eq("Вставить") {
                    return Some(Err(arity("Вставить", 2, args.len())));
                }
                let key = match args.first() {
                    Some(CompiledValue::String(key)) => key.clone(),
                    _ => {
                        return Some(Err(CompiledEvalError::TypeError {
                            at,
                            op: "метод Структура",
                            detail: "expected string key".to_string(),
                        }))
                    }
                };
                if eq("Вставить") {
                    if let Some((_, value)) = fields
                        .iter_mut()
                        .find(|(field, _)| crate::meta::eq_ignore_case(field, &key))
                    {
                        *value = args[1].clone();
                    } else {
                        fields.push((key, args[1].clone()));
                    }
                    return Some(Ok(CompiledValue::Undefined));
                }
                let value = fields
                    .iter()
                    .find(|(field, _)| crate::meta::eq_ignore_case(field, &key))
                    .map(|(_, value)| value.clone())
                    .unwrap_or(CompiledValue::Undefined);
                return Some(Ok(value));
            }
            if eq("Количество") {
                return Some(Ok(CompiledValue::Number(fields.len() as f64)));
            }
            if eq("Удалить") {
                if let Some(CompiledValue::String(key)) = args.first() {
                    fields.retain(|(field, _)| !crate::meta::eq_ignore_case(field, key));
                }
                return Some(Ok(CompiledValue::Undefined));
            }
            if eq("Очистить") {
                fields.clear();
                return Some(Ok(CompiledValue::Undefined));
            }
            None
        }
        _ => None,
    }
}

fn arity(name: &str, expected: usize, got: usize) -> CompiledEvalError {
    CompiledEvalError::Arity {
        name: name.to_string(),
        expected,
        got,
    }
}

fn call_builtin_function(
    name: &str,
    args: &[CompiledValue],
    at: usize,
) -> Option<Result<CompiledValue, CompiledEvalError>> {
    let eq = |candidate: &str| crate::meta::eq_ignore_case(name, candidate);
    if eq("НСтр") {
        let result = (|| {
            let text = match args.first() {
                Some(CompiledValue::String(s)) => s,
                _ => return Err(CompiledEvalError::TypeError {
                    at,
                    op: "НСтр",
                    detail: "expected the source string".to_string(),
                }),
            };
            let language = match args.get(1) {
                Some(CompiledValue::String(s)) => s.as_str(),
                _ => "ru",
            };
            let fallback = match args.get(2) {
                Some(CompiledValue::String(s)) => Some(s.as_str()),
                _ => None,
            };
            Ok(CompiledValue::String(nstr(text, language, fallback)))
        })();
        return Some(result);
    }
    if eq("ЗначениеЗаполнено") {
        return Some(Ok(CompiledValue::Bool(
            args.first().map(|v| v.is_filled()).unwrap_or(false),
        )));
    }
    if eq("СтрНайти") {
        let haystack = args.first().and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let needle = args.get(1).and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let (Some(haystack), Some(needle)) = (haystack, needle) else {
            return Some(Err(CompiledEvalError::TypeError {
                at,
                op: "СтрНайти",
                detail: "expected two strings".to_string(),
            }));
        };
        let position = haystack
            .find(needle)
            .map(|byte| haystack[..byte].chars().count() + 1)
            .unwrap_or(0);
        return Some(Ok(CompiledValue::Number(position as f64)));
    }
    if eq("СтрШаблон") {
        let template = args.first().and_then(|v| match v {
            CompiledValue::String(s) => Some(s.clone()),
            _ => None,
        });
        let Some(template) = template else {
            return Some(Err(CompiledEvalError::TypeError {
                at,
                op: "СтрШаблон",
                detail: "expected a template string".to_string(),
            }));
        };
        let mut result = String::new();
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] != '%' {
                result.push(chars[i]);
                i += 1;
                continue;
            }
            i += 1;
            if i >= chars.len() {
                result.push('%');
                break;
            }
            if chars[i] == '%' {
                result.push('%');
                i += 1;
                continue;
            }
            if chars[i].is_ascii_digit() {
                let mut number = 0usize;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    number = number * 10 + chars[i].to_digit(10).unwrap() as usize;
                    i += 1;
                }
                let Some(value) = args.get(number.wrapping_sub(1)) else {
                    return Some(Err(CompiledEvalError::TypeError {
                        at,
                        op: "СтрШаблон",
                        detail: format!("missing argument %{}", number),
                    }));
                };
                result.push_str(&value.display_1c());
                continue;
            }
            result.push('%');
            result.push(chars[i]);
            i += 1;
        }
        return Some(Ok(CompiledValue::String(result)));
    }
    if eq("СтрРазделить") {
        let text = args.first().and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let separator = args.get(1).and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let (Some(text), Some(separator)) = (text, separator) else {
            return Some(Err(CompiledEvalError::TypeError {
                at,
                op: "СтрРазделить",
                detail: "expected two strings".to_string(),
            }));
        };
        let include_empty = matches!(args.get(2), Some(CompiledValue::Bool(true)));
        let parts: Vec<CompiledValue> = if separator.is_empty() {
            text.chars().map(|c| CompiledValue::String(c.to_string())).collect()
        } else {
            text.split(separator)
                .filter(|part| include_empty || !part.is_empty())
                .map(|part| CompiledValue::String(part.to_string()))
                .collect()
        };
        return Some(Ok(CompiledValue::Array(parts)));
    }
    if eq("СтрСоединить") {
        let items = match args.first() {
            Some(CompiledValue::Array(items)) => items,
            _ => {
                return Some(Err(CompiledEvalError::TypeError {
                    at,
                    op: "СтрСоединить",
                    detail: "expected an array".to_string(),
                }))
            }
        };
        let separator = match args.get(1) {
            Some(CompiledValue::String(s)) => s.as_str(),
            None => " ",
            Some(other) => {
                return Some(Err(CompiledEvalError::TypeError {
                    at,
                    op: "СтрСоединить",
                    detail: format!("expected separator String, got {}", other.type_name()),
                }))
            }
        };
        let text = items.iter().map(|v| v.display_1c()).collect::<Vec<_>>().join(separator);
        return Some(Ok(CompiledValue::String(text)));
    }
    if eq("СтрНачинаетсяС") || eq("СтрЗаканчиваетсяНа") {
        let text = args.first().and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let part = args.get(1).and_then(|v| match v {
            CompiledValue::String(s) => Some(s.as_str()),
            _ => None,
        });
        let (Some(text), Some(part)) = (text, part) else {
            return Some(Err(CompiledEvalError::TypeError {
                at,
                op: "СтрНачинаетсяС",
                detail: "expected two strings".to_string(),
            }));
        };
        let result = if eq("СтрНачинаетсяС") {
            text.starts_with(part)
        } else {
            text.ends_with(part)
        };
        return Some(Ok(CompiledValue::Bool(result)));
    }
    None
}

fn nstr(text: &str, language: &str, fallback: Option<&str>) -> String {
    // Multi-language string: `ru = '...'; en = '...'` (1C uses fragments in
    // single or double quotes separated by ';').
    let mut first: Option<String> = None;
    let mut parsed_any = false;
    for fragment in text.split(';') {
        let fragment = fragment.trim();
        if fragment.is_empty() {
            continue;
        }
        let Some((code, value)) = fragment.split_once('=') else {
            continue;
        };
        parsed_any = true;
        let code = code.trim();
        let value = value.trim().trim_matches('\'').trim_matches('"');
        if first.is_none() {
            first = Some(value.to_string());
        }
        if code.eq_ignore_ascii_case(language) {
            return value.to_string();
        }
    }
    if !parsed_any {
        return text.to_string();
    }
    first
        .or_else(|| fallback.map(str::to_string))
        .unwrap_or_default()
}

fn date_parts(value: i64) -> (i64, i64, i64, i64, i64, i64) {
    let year = value / 10_000_000_000;
    let month = (value / 100_000_000) % 100;
    let day = (value / 1_000_000) % 100;
    let hour = (value / 10_000) % 100;
    let minute = (value / 100) % 100;
    let second = value % 100;
    (year, month, day, hour, minute, second)
}

fn join_date(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
    year * 10_000_000_000
        + month * 100_000_000
        + day * 1_000_000
        + hour * 10_000
        + minute * 100
        + second
}

fn make_date(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    at: usize,
) -> Result<i64, CompiledEvalError> {
    if !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return Err(CompiledEvalError::TypeError {
            at,
            op: "Дата",
            detail: format!(
                "invalid date components {}-{}-{} {}:{}:{}",
                year, month, day, hour, minute, second
            ),
        });
    }
    Ok(join_date(year, month, day, hour, minute, second))
}

fn parse_date_string(text: &str, at: usize) -> Result<i64, CompiledEvalError> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    let value = match digits.len() {
        8 => format!("{}000000", digits),
        12 => format!("{}00", digits),
        14 => digits,
        _ => {
            return Err(CompiledEvalError::TypeError {
                at,
                op: "Дата",
                detail: format!("cannot parse date string {:?}", text),
            })
        }
    };
    value.parse::<i64>().map_err(|_| CompiledEvalError::TypeError {
        at,
        op: "Дата",
        detail: format!("cannot parse date string {:?}", text),
    })
}

fn date_arg(
    value: &CompiledValue,
    at: usize,
    op: &'static str,
) -> Result<i64, CompiledEvalError> {
    match value {
        CompiledValue::Date(d) => Ok(*d),
        CompiledValue::Number(n) => Ok(*n as i64),
        other => Err(CompiledEvalError::TypeError {
            at,
            op,
            detail: format!("expected Date, got {}", other.type_name()),
        }),
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    days_from_civil(next_year, next_month, 1) - days_from_civil(year, month, 1)
}

fn add_months(value: i64, months: i64) -> i64 {
    let (year, month, day, hour, minute, second) = date_parts(value);
    let total = year * 12 + (month - 1) + months;
    let new_year = total.div_euclid(12);
    let new_month = total.rem_euclid(12) + 1;
    let new_day = day.min(days_in_month(new_year, new_month));
    join_date(new_year, new_month, new_day, hour, minute, second)
}

fn day_of_year(year: i64, month: i64, day: i64) -> i64 {
    days_from_civil(year, month, day) - days_from_civil(year, 1, 1) + 1
}

fn iso_week(year: i64, month: i64, day: i64) -> (i64, i64) {
    let days = days_from_civil(year, month, day);
    let dow = (days + 3).rem_euclid(7);
    let thursday = days - dow + 3;
    let (iso_year, _, _) = civil_from_days(thursday);
    let week = (thursday - days_from_civil(iso_year, 1, 1)) / 7 + 1;
    (iso_year, week)
}

/// `ТекущаяДата()` as a packed 1C date. Modeled as UTC: the crate has no
/// local-timezone database, so the result may differ from 1C by the local
/// offset (documented limitation, not a guessed local time).
fn current_date_1c() -> i64 {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    join_date(
        year,
        month,
        day,
        remainder / 3600,
        remainder / 60 % 60,
        remainder % 60,
    )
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

        // Unsupported opcode (`Exec`, 52) is reported with its mnemonic.
        let procs = vec![proc_entry("Exec", 17, 0, 0, &[], &[])];
        let image = build_image(&[(52, 0), (45, 0)], &[], &[], &procs);
        let m = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = m.eval_proc("Exec", &[]).unwrap_err();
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
        // Unknown method call on a value without a host is explicit.
        let procs = vec![proc_entry("Method", 17, 0, 0, &[], &[])];
        let image = build_image(
            &[(4, 0), (18, 0), (21, 1), (45, 0)],
            &[s_const("obj"), s_const("Найти")],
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

    /// Real compiled common modules from УАТ/ЗУП/УПП (read-only). Prints
    /// before/after opcode-support shares and checks the VM covers the bulk of
    /// the compiled procedures. Enabled by `REMOVE1C_REAL_BASE_TEST=1`
    /// (optionally `REMOVE1C_REAL_CONFIG_DIR`).
    #[test]
    fn w28_12_real_compiled_modules_support_guarded() {
        if std::env::var("REMOVE1C_REAL_BASE_TEST").ok().as_deref() != Some("1") {
            return;
        }
        fn find_file(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            for entry in std::fs::read_dir(dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
                        return Some(path);
                    }
                } else if path.is_dir() {
                    if let Some(found) = find_file(&path, name) {
                        return Some(found);
                    }
                }
            }
            None
        }
        // Opcodes the minimal VM supported before W28-12.
        fn legacy_supported(module: &CompiledModule, index: usize) -> bool {
            let Some(body) = module.body(index) else {
                return false;
            };
            body.iter().all(|c| {
                matches!(
                    c.opcode,
                    0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 16 | 17 | 18 | 19 | 22
                        | 23 | 24 | 25 | 26 | 27 | 28 | 29 | 30 | 31 | 33 | 34 | 35 | 36
                        | 37 | 38 | 39 | 40 | 41 | 43
                ) || (c.opcode == 45 && c.arg == 0)
            })
        }
        let config_dir = std::env::var("REMOVE1C_REAL_CONFIG_DIR").unwrap_or_else(|_| {
            r"C:\Users\victor\Desktop\Projects\1с\configs".to_string()
        });
        let mut checked = 0;
        for (label, file_name) in [
            ("UAT", "UATProf_2.2.31.1.cf"),
            ("ZUP", "HRM_3_1_40_24_cf.cf"),
            ("UPP", "Enterprise_1_3_290_1_cf.cf"),
        ] {
            let Some(path) = find_file(std::path::Path::new(&config_dir), file_name) else {
                println!("W28-12 REAL {}: skipped ({} not found)", label, file_name);
                continue;
            };
            let started = std::time::Instant::now();
            let modules = crate::meta::loader::load_compiled_common_modules_from_cf(&path)
                .expect("load real compiled common modules");
            let mut stats = CompiledSupportStats::default();
            let mut legacy = 0usize;
            for m in &modules {
                let module_stats = m.module.support_stats();
                stats.compiled_procs += module_stats.compiled_procs;
                stats.supported_procs += module_stats.supported_procs;
                stats.commands += module_stats.commands;
                stats.supported_commands += module_stats.supported_commands;
                for (name, count) in module_stats.unsupported_opcodes {
                    *stats.unsupported_opcodes.entry(name).or_default() += count;
                }
                for (name, count) in module_stats.external_calls {
                    *stats.external_calls.entry(name).or_default() += count;
                }
                for (index, proc) in m.module.procs.iter().enumerate() {
                    if !proc.is_external() && legacy_supported(&m.module, index) {
                        legacy += 1;
                    }
                }
            }
            println!(
                "W28-12 REAL {}: {} compiled modules, compiled procs {}, legacy-supported {} ({:.1}%), \
                 supported now {} ({:.1}%), commands {}/{} ({:.1}%), unsupported {:?}, external routines {}, load {:.1}s",
                label,
                modules.len(),
                stats.compiled_procs,
                legacy,
                if stats.compiled_procs == 0 { 0.0 } else { legacy as f64 * 100.0 / stats.compiled_procs as f64 },
                stats.supported_procs,
                stats.proc_ratio() * 100.0,
                stats.supported_commands,
                stats.commands,
                stats.command_ratio() * 100.0,
                stats.unsupported_opcodes,
                stats.external_calls.len(),
                started.elapsed().as_secs_f64(),
            );
            if stats.compiled_procs == 0 {
                println!("W28-12 REAL {}: no compiled common modules", label);
                continue;
            }
            assert!(
                stats.supported_procs >= legacy,
                "{}: support regressed ({} < {})",
                label,
                stats.supported_procs,
                legacy
            );
            assert!(
                stats.proc_ratio() >= 0.8,
                "{}: supported procedure share {:.1}% is below 80%",
                label,
                stats.proc_ratio() * 100.0
            );
            checked += 1;
        }
        if checked == 0 {
            println!("W28-12 REAL: no configurations found under {}", config_dir);
        }
    }


    fn d_const(value: i64) -> String {
        format!("{{\"D\",{}}}", value)
    }

    struct TestHost {
        field: CompiledValue,
        globals: Vec<(String, CompiledValue)>,
        calls: Vec<String>,
    }

    impl TestHost {
        fn new() -> Self {
            TestHost {
                field: CompiledValue::Undefined,
                globals: Vec::new(),
                calls: Vec::new(),
            }
        }
    }

    impl CompiledHost for TestHost {
        fn get_global(&mut self, name: &str) -> Option<CompiledValue> {
            self.calls.push(format!("global:{}", name));
            self.globals
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        }

        fn get_property(
            &mut self,
            _receiver: &CompiledValue,
            name: &str,
        ) -> Result<Option<CompiledValue>, CompiledEvalError> {
            self.calls.push(format!("get:{}", name));
            match name {
                "Имя" => Ok(Some(CompiledValue::String("объект".into()))),
                "Поле" => Ok(Some(self.field.clone())),
                _ => Ok(None),
            }
        }

        fn set_property(
            &mut self,
            _receiver: &CompiledValue,
            name: &str,
            value: CompiledValue,
        ) -> Result<bool, CompiledEvalError> {
            self.calls.push(format!("set:{}", name));
            if name == "Поле" {
                self.field = value;
                return Ok(true);
            }
            Ok(false)
        }

        fn call_method(
            &mut self,
            _receiver: &CompiledValue,
            name: &str,
            args: &[CompiledValue],
        ) -> Result<Option<CompiledValue>, CompiledEvalError> {
            self.calls.push(format!("method:{}", name));
            if name == "Умножить" {
                if let Some(CompiledValue::Number(n)) = args.first() {
                    return Ok(Some(CompiledValue::Number(n * 2.0)));
                }
            }
            Ok(None)
        }

        fn call_function(
            &mut self,
            name: &str,
            args: &[CompiledValue],
        ) -> Result<Option<CompiledValue>, CompiledEvalError> {
            self.calls.push(format!("function:{}", name));
            if name == "Внешняя" {
                return Ok(Some(CompiledValue::String(format!("ext{}", args.len()))));
            }
            Ok(None)
        }

        fn new_object(
            &mut self,
            class: &str,
            _args: &[CompiledValue],
        ) -> Result<Option<CompiledValue>, CompiledEvalError> {
            self.calls.push(format!("new:{}", class));
            if class == "Класс" {
                return Ok(Some(CompiledValue::Structure(vec![(
                    "Имя".into(),
                    CompiledValue::String("создан".into()),
                )])));
            }
            Ok(None)
        }
    }

    #[test]
    fn evaluator_dispatches_properties_methods_calls_and_new_to_host() {
        let mut c: Vec<(u32, i64)> = Vec::new();
        // 0: read property "Имя"
        let read_name = c.len();
        c.extend([(2, 0), (12, 0), (17, 0), (45, 0)]);
        // 4: write then read "Поле"
        let write_field = c.len();
        c.extend([
            (2, 0),
            (12, 1),
            (4, 2),
            (16, 0),
            (2, 0),
            (12, 1),
            (17, 0),
            (45, 0),
        ]);
        // 12: method "Умножить"(10)
        let method = c.len();
        c.extend([
            (2, 0),
            (4, 3),
            (18, 1),
            (21, 4),
            (5, 0),
            (17, 0),
            (45, 0),
        ]);
        // 19: New "Класс"
        let construct = c.len();
        c.extend([(4, 5), (18, 0), (51, 5), (17, 0), (45, 0)]);
        // 24: external "Внешняя"()
        let external = c.len();
        c.extend([(18, 0), (19, 1), (5, 0), (17, 0), (45, 0)]);
        // 29: uninitialized global "Глобал" resolved by the host
        let global = c.len();
        c.extend([(2, 1), (17, 0), (45, 0)]);
        // 32: New "КлючИЗначение"("k", 5).Значение
        let key_value = c.len();
        c.extend([
            (4, 6),
            (4, 7),
            (4, 8),
            (18, 2),
            (51, 6),
            (12, 9),
            (17, 0),
            (45, 0),
        ]);

        let consts = vec![
            s_const("Имя"),
            s_const("Поле"),
            n_const(42),
            n_const(10),
            s_const("Умножить"),
            s_const("Класс"),
            s_const("КлючИЗначение"),
            s_const("k"),
            n_const(5),
            s_const("Значение"),
        ];
        let vars = vec![var_entry("Объект", 2, -1), var_entry("Глобал", 2, -1)];
        let procs = vec![
            proc_entry("Тест", 17, 0, read_name, &[], &[]),
            proc_entry("Внешняя", 33, 0, 0, &[], &[]),
            proc_entry("Поле", 17, 0, write_field, &[], &[]),
            proc_entry("Метод", 17, 0, method, &[], &[]),
            proc_entry("Новый", 17, 0, construct, &[], &[]),
            proc_entry("Внешний", 17, 0, external, &[], &[]),
            proc_entry("Глобал", 17, 0, global, &[], &[]),
            proc_entry("Пара", 17, 0, key_value, &[], &[]),
        ];
        let image = build_image(&c, &consts, &vars, &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();

        let mut host = TestHost::new();
        host.globals
            .push(("Глобал".to_string(), CompiledValue::Number(7.0)));
        let mut vm = CompiledVm::with_host(&module, &mut host);
        vm.globals_mut()[0] = CompiledValue::String("obj".into());
        assert_eq!(
            vm.call("Тест", &[]).unwrap(),
            CompiledValue::String("объект".into())
        );
        assert_eq!(
            vm.call("Поле", &[]).unwrap(),
            CompiledValue::Number(42.0)
        );
        assert_eq!(
            vm.call("Метод", &[]).unwrap(),
            CompiledValue::Number(20.0)
        );
        assert_eq!(
            vm.call("Новый", &[]).unwrap(),
            CompiledValue::Structure(vec![(
                "Имя".into(),
                CompiledValue::String("создан".into())
            )])
        );
        assert_eq!(
            vm.call("Внешний", &[]).unwrap(),
            CompiledValue::String("ext0".into())
        );
        assert_eq!(
            vm.call("Глобал", &[]).unwrap(),
            CompiledValue::Number(7.0)
        );
        assert_eq!(
            vm.call("Пара", &[]).unwrap(),
            CompiledValue::Number(5.0)
        );
    }

    #[test]
    fn evaluator_iterates_with_shared_iterator_and_temporaries() {
        // Mirrors the real 1C pattern:
        //   PutTmp; LdTmp; collection; Iter; Assign   (temp = iterator)
        //   loop: iterCopy = temp; Next; JmpFalse end; item = iterCopy;
        //         sum = sum + item; iterCopy = Undefined; Jmp loop
        let commands: Vec<(u32, i64)> = vec![
            (3, 0),
            (48, 0),
            (49, 0),
            (3, 0),
            (14, 0),
            (16, 0),
            (3, 3),
            (4, 0),
            (16, 0),
            (3, 2),
            (49, 0),
            (16, 0),
            (3, 2),
            (15, 0),
            (40, 27),
            (3, 1),
            (3, 2),
            (16, 0),
            (3, 3),
            (3, 3),
            (3, 1),
            (24, 0),
            (16, 0),
            (3, 2),
            (8, 0),
            (16, 0),
            (39, 9),
            (50, 1),
            (3, 3),
            (17, 0),
            (45, 0),
        ];
        let procs = vec![proc_entry(
            "Сумма",
            1,
            1,
            0,
            &[
                var_entry("Коллекция", 5, -1),
                var_entry("Элемент", 1, -1),
                var_entry("Итератор", 1, -1),
                var_entry("Сумма", 1, -1),
            ],
            &[no_value()],
        )];
        let image = build_image(&commands, &[n_const(0)], &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            module
                .eval_proc(
                    "Сумма",
                    &[CompiledValue::Array(vec![
                        CompiledValue::Number(1.0),
                        CompiledValue::Number(2.0),
                        CompiledValue::Number(3.0),
                    ])]
                )
                .unwrap(),
            CompiledValue::Number(6.0)
        );
        // Strings are not iterable in 1C; the VM says so explicitly.
        let err = module
            .eval_proc("Сумма", &[CompiledValue::String("abc".into())])
            .unwrap_err();
        assert!(matches!(err, CompiledEvalError::TypeError { op: "Iter", .. }), "{}", err);
    }

    #[test]
    fn evaluator_handles_exceptions_and_uncaught_raise() {
        // Caught raise: BeginTry handler; Raise; handler: ИнформацияОбОшибке; Ret
        let commands = [
            (44, 6),
            (4, 0),
            (47, 1),
            (45, 0),
            (39, 10),
            (0, 0),
            (128, 0),
            (17, 0),
            (45, 0),
            (0, 0),
            (22, 0),
        ];
        let procs = vec![proc_entry("Ловить", 1, 0, 0, &[], &[])];
        let image = build_image(&commands, &[s_const("boom")], &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            module.eval_proc("Ловить", &[]).unwrap(),
            CompiledValue::String("boom".into())
        );

        // Uncaught raise propagates as an explicit error.
        let commands = [(4, 0), (47, 1), (45, 0)];
        let procs = vec![proc_entry("Бросить", 1, 0, 0, &[], &[])];
        let image = build_image(&commands, &[s_const("boom")], &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = module.eval_proc("Бросить", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::Raised { value } if *value == CompiledValue::String("boom".into())),
            "{}",
            err
        );

        // Runtime division by zero is caught and described.
        let commands = [
            (44, 7),
            (4, 0),
            (4, 1),
            (27, 0),
            (45, 0),
            (39, 11),
            (0, 0),
            (106, 0),
            (17, 0),
            (45, 0),
            (0, 0),
            (22, 0),
        ];
        let procs = vec![proc_entry("Делить", 1, 0, 0, &[], &[])];
        let image = build_image(&commands, &[n_const(1), n_const(0)], &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        match module.eval_proc("Делить", &[]).unwrap() {
            CompiledValue::String(text) => {
                assert!(text.contains("division by zero"), "{}", text)
            }
            other => panic!("unexpected {:?}", other),
        }
    }

    #[test]
    fn evaluator_runs_string_date_and_math_builtins() {
        let mut c: Vec<(u32, i64)> = Vec::new();
        let routines: Vec<(&str, Vec<(u32, i64)>)> = vec![
            ("Найти", vec![(4, 0), (4, 1), (60, 0), (17, 0), (45, 0)]),
            ("Лев", vec![(4, 2), (4, 3), (57, 0), (17, 0), (45, 0)]),
            ("Месяц", vec![(4, 4), (83, 0), (17, 0), (45, 0)]),
            ("ДобМесяц", vec![(4, 4), (4, 5), (75, 0), (17, 0), (45, 0)]),
            ("Pow", vec![(4, 6), (4, 7), (119, 0), (17, 0), (45, 0)]),
            ("Сред", vec![(4, 2), (4, 6), (4, 3), (59, 0), (17, 0), (45, 0)]),
            ("Заменить", vec![(4, 0), (4, 1), (4, 8), (100, 0), (17, 0), (45, 0)]),
            ("Тип", vec![(4, 6), (107, 0), (17, 0), (45, 0)]),
            (
                "ВызватьНСтр",
                vec![(4, 9), (18, 1), (19, 9), (5, 0), (17, 0), (45, 0)],
            ),
        ];
        let mut procs = Vec::new();
        for (name, body) in routines {
            let entry = c.len();
            c.extend(body);
            procs.push(proc_entry(name, 1, 0, entry, &[], &[]));
        }
        procs.push(proc_entry("НСтр", 33, 0, 0, &[], &[]));
        let consts = vec![
            s_const("abcabc"),
            s_const("b"),
            s_const("Hello"),
            n_const(2),
            d_const(20240131120000),
            n_const(1),
            n_const(2),
            n_const(3),
            s_const("X"),
            s_const("ru = 'текст'; en = 'text'"),
        ];
        let image = build_image(&c, &consts, &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        assert_eq!(
            module.eval_proc("Найти", &[]).unwrap(),
            CompiledValue::Number(2.0)
        );
        assert_eq!(
            module.eval_proc("Лев", &[]).unwrap(),
            CompiledValue::String("He".into())
        );
        assert_eq!(
            module.eval_proc("Месяц", &[]).unwrap(),
            CompiledValue::Number(1.0)
        );
        assert_eq!(
            module.eval_proc("ДобМесяц", &[]).unwrap(),
            CompiledValue::Date(20240229120000)
        );
        assert_eq!(
            module.eval_proc("Pow", &[]).unwrap(),
            CompiledValue::Number(8.0)
        );
        assert_eq!(
            module.eval_proc("Сред", &[]).unwrap(),
            CompiledValue::String("el".into())
        );
        assert_eq!(
            module.eval_proc("Заменить", &[]).unwrap(),
            CompiledValue::String("aXcaXc".into())
        );
        assert_eq!(
            module.eval_proc("Тип", &[]).unwrap(),
            CompiledValue::Type("Число".into())
        );
        assert_eq!(
            module.eval_proc("ВызватьНСтр", &[]).unwrap(),
            CompiledValue::String("текст".into())
        );
    }

    #[test]
    fn evaluator_reports_unimplemented_builtins_and_missing_host_explicitly() {
        let procs = vec![
            proc_entry("Вычислить", 1, 0, 0, &[], &[]),
            proc_entry("Метод", 1, 0, 3, &[], &[]),
            proc_entry("Свойство", 1, 0, 7, &[], &[]),
        ];
        let commands = [
            (4, 0),
            (109, 0),
            (45, 0),
            (4, 1),
            (18, 0),
            (20, 1),
            (45, 0),
            (4, 2),
            (12, 3),
            (17, 0),
            (45, 0),
        ];
        let consts = vec![
            s_const("1+1"),
            s_const("НеизвестныйМетод"),
            s_const("obj"),
            s_const("Поле"),
        ];
        let image = build_image(&commands, &consts, &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let err = module.eval_proc("Вычислить", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::UnsupportedBuiltin { name } if name == "Вычислить"),
            "{}",
            err
        );
        let err = module.eval_proc("Метод", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::UnsupportedMethod { method } if method == "НеизвестныйМетод"),
            "{}",
            err
        );
        let err = module.eval_proc("Свойство", &[]).unwrap_err();
        assert!(
            matches!(&err, CompiledEvalError::HostUnavailable { operation } if operation.contains("Поле")),
            "{}",
            err
        );
    }

    #[test]
    fn support_stats_reports_supported_and_unsupported_procedures() {
        let procs = vec![
            proc_entry("Ок", 1, 0, 0, &[], &[]),
            proc_entry("Плохо", 1, 0, 3, &[], &[]),
            proc_entry("Внешняя", 33, 0, 0, &[], &[]),
        ];
        let commands = [(4, 0), (17, 0), (45, 0), (4, 0), (109, 0), (45, 0)];
        let image = build_image(&commands, &[n_const(1)], &[], &procs);
        let module = CompiledModule::from_image_bytes(image.as_bytes()).unwrap();
        let stats = module.support_stats();
        assert_eq!(stats.compiled_procs, 2);
        assert_eq!(stats.supported_procs, 1);
        assert_eq!(stats.commands, 6);
        assert_eq!(stats.supported_commands, 5);
        assert_eq!(stats.unsupported_opcodes.get("Вычислить"), Some(&1));
        assert!((stats.proc_ratio() - 0.5).abs() < f64::EPSILON);
    }
}
