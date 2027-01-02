//! AST of the 1C built-in language.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Pos,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Number(f64),
    Str(String),
    DateLit(String),
    Bool(bool),
    Undefined,
    Null,
    Var(String),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    /// `Ждать <expr>` / `Await <expr>`: result of an asynchronous call.
    /// The interpreter is synchronous, so awaiting yields the value itself.
    Await(Box<Expr>),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// Function call or builtin call: `Сообщить(Текст)`.
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// Field access without call: `Структура.Ключ`.
    Field {
        target: Box<Expr>,
        name: String,
    },
    /// Method call: `Строка.ВРег()` / `Массив.Добавить(1)`.
    Method {
        target: Box<Expr>,
        name: String,
        args: Vec<Expr>,
    },
    /// `?(Условие, Истина, Ложь)` conditional expression.
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    New {
        /// Empty for the dynamic form `Новый(Тип, ...)`.
        type_name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone)]
pub enum LValue {
    Var(String),
    Field { target: Box<Expr>, name: String },
    Index { target: Box<Expr>, index: Box<Expr> },
}

#[derive(Debug, Clone)]
pub enum Stmt {
    /// A statement with its 1-based source line (the parser wraps every
    /// statement); the interpreter unwraps it and can trace execution.
    Located(usize, Box<Stmt>),
    VarDecl(Vec<String>),
    Assign {
        target: LValue,
        value: Expr,
    },
    ExprStmt(Expr),
    If {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_branch: Vec<Stmt>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    ForEach {
        var: String,
        iter: Expr,
        body: Vec<Stmt>,
    },
    ForRange {
        var: String,
        start: Expr,
        end: Expr,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    Try {
        body: Vec<Stmt>,
        handler: Vec<Stmt>,
    },
    /// `ВызватьИсключение [Выражение]` — without any argument re-raises the
    /// exception currently being handled. The extended form
    /// `ВызватьИсключение(Текст, Категория, ...)` is stored as its argument
    /// list; the first argument is the error text.
    Raise(Vec<Expr>),
}

/// Compilation directive of a procedure/function (`&НаКлиенте`, ...).
///
/// Directives decide where the routine runs: client routines cannot access
/// the infobase directly, while server routines run on the server. A client
/// routine calling a server routine crosses that boundary (see the
/// interpreter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineDirective {
    Client,
    Server,
    ServerNoContext,
    ClientAtServerNoContext,
}

impl RoutineDirective {
    /// Parses a directive line such as `&НаСервереБезКонтекста`.
    pub fn from_directive_line(line: &str) -> Option<Self> {
        let directive = line.trim().strip_prefix('&')?.to_lowercase();
        match directive.split_whitespace().next().unwrap_or("") {
            "наклиенте" | "atclient" => Some(RoutineDirective::Client),
            "насервере" | "atserver" => Some(RoutineDirective::Server),
            "насерверебезконтекста" | "atservernocontext" => {
                Some(RoutineDirective::ServerNoContext)
            }
            "наклиентенасерверебезконтекста" | "atclientatservernocontext" => {
                Some(RoutineDirective::ClientAtServerNoContext)
            }
            _ => None,
        }
    }

    /// `true` when the routine runs in the client context.
    pub fn is_client(self) -> bool {
        self == RoutineDirective::Client
    }

    /// `true` when the routine may access the infobase directly.
    pub fn can_access_database(self) -> bool {
        !self.is_client()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RoutineDirective::Client => "Client",
            RoutineDirective::Server => "Server",
            RoutineDirective::ServerNoContext => "ServerNoContext",
            RoutineDirective::ClientAtServerNoContext => "ClientAtServerNoContext",
        }
    }
}

#[derive(Debug, Clone)]
pub struct FunctionDef {
    pub name: String,
    pub params: Vec<String>,
    /// Whether each parameter was declared with `Знач` (passed by value, not
    /// written back to the caller after the call).
    pub by_val: Vec<bool>,
    /// Default parameter expressions aligned with `params` (`Неопределено` if
    /// no default was declared).
    pub defaults: Vec<Option<Expr>>,
    pub body: Vec<Stmt>,
    pub is_function: bool,
    pub exported: bool,
    /// Declared with `Асинх`/`Async` (the interpreter runs it synchronously).
    pub is_async: bool,
    /// Compilation directive declared before the routine, if any.
    pub directive: Option<RoutineDirective>,
    /// Local variables assigned in the routine (precomputed once at parse
    /// time, used to initialize the call frame).
    pub assigned_vars: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Module {
    pub vars: Vec<String>,
    pub functions: Vec<FunctionDef>,
    pub body: Vec<Stmt>,
}
