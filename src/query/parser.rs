//! Recursive-descent parser for 1C queries (slice 2: joins, grouping,
//! aggregates and richer predicates).

use super::lexer::{tokenize, Tok};
use super::QueryError;

/// Synthetic source name used for `ВЫБРАТЬ` without an `ИЗ` clause.
pub const SELECT_WITHOUT_FROM: &str = "__select_without_from__";

#[derive(Debug, Clone)]
pub struct Query {
    pub distinct: bool,
    pub top: Option<usize>,
    pub select: Vec<SelectItem>,
    pub source: SourceRef,
    pub joins: Vec<JoinClause>,
    pub where_expr: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub auto_order: bool,
    /// `ОБЪЕДИНИТЬ [ВСЕ]` branches appended to this query (left-to-right).
    pub unions: Vec<UnionQuery>,
    /// `ПОМЕСТИТЬ <ИмяВТ>`: the result is stored in a temporary table.
    pub into: Option<String>,
    /// Parsed `ИТОГИ ... ПО ...` clause (modeled: accepted, no flat rows).
    pub totals: Option<TotalsClause>,
}

/// `ИТОГИ <агрегаты> ПО [ОБЩИЕ,] <поля>` clause of a query.
#[derive(Debug, Clone, Default)]
pub struct TotalsClause {
    pub aggregates: Vec<Expr>,
    pub overall: bool,
    pub groups: Vec<String>,
}

/// One statement of a query package (statements are `;`-separated).
#[derive(Debug, Clone)]
pub enum Statement {
    Query(Query),
    /// `УНИЧТОЖИТЬ <ИмяВТ>`.
    Destroy(String),
}

/// One `ОБЪЕДИНИТЬ` / `ОБЪЕДИНИТЬ ВСЕ` branch.
#[derive(Debug, Clone)]
pub struct UnionQuery {
    pub all: bool,
    pub query: Query,
}

#[derive(Debug, Clone)]
pub struct SourceRef {
    pub path: Vec<String>,
    /// Virtual table arguments; `None` = omitted positional argument
    /// (`Обороты(, КонецПериода)`).
    pub args: Vec<Option<Expr>>,
    pub alias: Option<String>,
    /// Nested query source: `ИЗ (ВЫБРАТЬ ...) КАК П`. When set, `path` is empty.
    pub subquery: Option<Box<Query>>,
    /// Parameter source `ИЗ &ИмяТаблицы` / `ИЗ &ТЗ`. When set, `path` is empty.
    pub param: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    /// Comma-separated source in FROM (`ИЗ А, Б`) = cartesian product.
    Cross,
}

#[derive(Debug, Clone)]
pub struct JoinClause {
    pub kind: JoinKind,
    pub source: SourceRef,
    /// None only for `Cross` (comma) joins.
    pub on: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Sum,
    Count,
    Max,
    Min,
    Avg,
}

#[derive(Debug, Clone)]
pub enum SelectItem {
    Star,
    /// `Alias.*` / `Source.Path.*`: expands all fields of the named source.
    QualifiedStar(Vec<String>),
    Expr { expr: Expr, alias: Option<String> },
}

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
    Refs,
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
    Field(Vec<String>),
    Param(String),
    Aggregate { func: AggFunc, arg: Option<Box<Expr>>, distinct: bool },
    /// `ВЫБОР [выражение] КОГДА ... ТОГДА ... [ИНАЧЕ ...] КОНЕЦ`.
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        else_expr: Option<Box<Expr>>,
    },
    /// Non-aggregate query function call (`ЕСТЬNULL`, `ПОДСТРОКА`, ...).
    Func { name: String, args: Vec<Expr> },
    /// `ЗНАЧЕНИЕ(Справочник.X.ПустаяСсылка)` / enum/constant reference.
    ValueRef(Vec<String>),
    /// `ВЫРАЗИТЬ(выражение КАК Тип)` (modeled cast).
    Cast { expr: Box<Expr>, type_name: String },
    /// Postfix field dereference on a primary expression, e.g.
    /// `ВЫРАЗИТЬ(Т.Сотрудник КАК Справочник.Сотрудники).ФизическоеЛицо`.
    Deref { expr: Box<Expr>, path: Vec<String> },
    /// `выражение ССЫЛКА <ИмяТаблицы>`: checks that a value is a reference to
    InList { expr: Box<Expr>, list: Vec<Expr> },
    /// Parenthesized tuple `(a, b, ...)` used e.g. in
    /// `(a, b) В (ВЫБРАТЬ ...)`.
    Tuple(Vec<Expr>),
    /// `expr В (ВЫБРАТЬ ...)`; subquery must return one column (or as many
    /// columns as the left-hand tuple).
    InSubquery { expr: Box<Expr>, query: Box<Query> },
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr> },
    Like { expr: Box<Expr>, pattern: Box<Expr>, escape: Option<Box<Expr>> },
    IsNull { expr: Box<Expr>, negated: bool },
    Unary { op: UnOp, expr: Box<Expr> },
    Binary { op: BinOp, left: Box<Expr>, right: Box<Expr> },
}

#[derive(Debug, Clone)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
}

/// Parses a query or a `;`-separated query package (with `ПОМЕСТИТЬ` and
/// `УНИЧТОЖИТЬ` statements).
pub fn parse_package(src: &str) -> Result<Vec<Statement>, QueryError> {
    let tokens = tokenize(src)?;
    let mut p = Parser { tokens, pos: 0 };
    let mut statements = Vec::new();
    loop {
        while p.eat_tok(&Tok::Semicolon) {}
        if matches!(p.peek(), Tok::Eof) {
            break;
        }
        if p.peek_word(&["уничтожить", "destroy", "drop"]) {
            p.advance();
            let name = p.parse_alias_name()?;
            statements.push(Statement::Destroy(name));
        } else {
            let query = p.parse()?;
            statements.push(Statement::Query(query));
        }
        if p.eat_tok(&Tok::Semicolon) {
            continue;
        }
        if matches!(p.peek(), Tok::Eof) {
            break;
        }
        return Err(QueryError::Syntax(format!(
            "unexpected token {:?}",
            p.peek()
        )));
    }
    if statements.is_empty() {
        return Err(QueryError::Syntax("empty query text".into()));
    }
    Ok(statements)
}

/// Parses a single query (a package with one SELECT statement).
#[allow(dead_code)]
pub fn parse_query(src: &str) -> Result<Query, QueryError> {
    let mut statements = parse_package(src)?;
    if statements.len() != 1 {
        return Err(QueryError::Syntax(
            "expected a single query statement".into(),
        ));
    }
    match statements.remove(0) {
        Statement::Query(q) => Ok(q),
        Statement::Destroy(_) => Err(QueryError::Syntax("expected SELECT query".into())),
    }
}

struct Parser {
    tokens: Vec<Tok>,
    pos: usize,
}

fn words_include(word: &str, words: &[&str]) -> bool {
    let lower = word.to_lowercase();
    words.iter().any(|w| *w == lower)
}

fn is_clause_word(word: &str) -> bool {
    words_include(
        word,
        &[
            "где",
            "where",
            "сгруппировать",
            "group",
            "имеющие",
            "having",
            "упорядочить",
            "order",
            "автоупорядочивание",
            "autoorder",
            "объединить",
            "union",
            "итоги",
            "totals",
            "индексировать",
            "index",
        ],
    )
}

fn is_join_word(word: &str) -> bool {
    words_include(
        word,
        &[
            "соединение",
            "join",
            "левое",
            "left",
            "правое",
            "right",
            "внутреннее",
            "inner",
            "полное",
            "full",
            "внешнее",
            "outer",
        ],
    )
}

fn is_source_alias_stop(word: &str) -> bool {
    is_clause_word(word) || is_join_word(word) || words_include(word, &["по", "on"])
}

fn maybe_negate(expr: Expr, negated: bool) -> Expr {
    if negated {
        Expr::Unary {
            op: UnOp::Not,
            expr: Box::new(expr),
        }
    } else {
        expr
    }
}

fn aggregate_func(word: &str) -> Option<AggFunc> {
    match word {
        "сумма" | "sum" => Some(AggFunc::Sum),
        "количество" | "count" => Some(AggFunc::Count),
        "максимум" | "max" | "макс" => Some(AggFunc::Max),
        "минимум" | "min" | "мин" => Some(AggFunc::Min),
        "среднее" | "avg" => Some(AggFunc::Avg),
        _ => None,
    }
}

/// True when the call starting at `lparen_pos` has a comma at the top level
/// of its argument list (`МИН(1, 5, 3)` is the scalar form, while `МИН(Цена)`
/// is the 1C aggregate alias).
fn call_has_top_level_comma(tokens: &[Tok], lparen_pos: usize) -> bool {
    let mut depth = 0usize;
    for tok in tokens.iter().skip(lparen_pos) {
        match tok {
            Tok::LParen => depth += 1,
            Tok::RParen => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Tok::Comma if depth == 1 => return true,
            _ => {}
        }
    }
    false
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Tok {
        let i = self.pos.min(self.tokens.len() - 1);
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        self.tokens[i].clone()
    }

    fn eat_tok(&mut self, tok: &Tok) -> bool {
        if self.peek() == tok {
            self.advance();
            true
        } else {
            false
        }
    }

    fn peek_word(&self, words: &[&str]) -> bool {
        match self.peek() {
            Tok::Ident(w) => words_include(w, words),
            _ => false,
        }
    }

    fn eat_word(&mut self, words: &[&str]) -> bool {
        if self.peek_word(words) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_word(&mut self, words: &[&str], what: &str) -> Result<(), QueryError> {
        if self.eat_word(words) {
            Ok(())
        } else {
            Err(QueryError::Syntax(format!(
                "expected {}, found {:?}",
                what,
                self.peek()
            )))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<String, QueryError> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            other => Err(QueryError::Syntax(format!(
                "expected {}, found {:?}",
                what, other
            ))),
        }
    }

    fn parse(&mut self) -> Result<Query, QueryError> {
        let mut query = if self.eat_tok(&Tok::LParen) {
            let inner = self.parse()?;
            while self.eat_tok(&Tok::Semicolon) {}
            if !self.eat_tok(&Tok::RParen) {
                return Err(QueryError::Syntax(format!(
                    "expected ')' after parenthesized query, found {:?}",
                    self.peek()
                )));
            }
            inner
        } else {
            self.parse_select_no_order()?
        };
        while self.eat_word(&["объединить", "union"]) {
            let all = self.eat_word(&["все", "all"]);
            let branch = if self.eat_tok(&Tok::LParen) {
                let branch = self.parse()?;
                while self.eat_tok(&Tok::Semicolon) {}
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')' after UNION branch, found {:?}",
                        self.peek()
                    )));
                }
                branch
            } else {
                self.parse_select_no_order()?
            };
            query.unions.push(UnionQuery { all, query: branch });
        }

        let mut order_by = Vec::new();
        let mut auto_order = false;
        let mut totals = None;
        loop {
            if order_by.is_empty() && self.peek_word(&["упорядочить", "order"]) {
                self.advance();
                self.expect_word(&["по", "by"], "ПО/BY")?;
                loop {
                    let expr = self.parse_expr()?;
                    let desc = if self.eat_word(&["убыв", "desc"]) {
                        true
                    } else {
                        let _ = self.eat_word(&["возр", "asc"]);
                        false
                    };
                    order_by.push(OrderItem { expr, desc });
                    if self.eat_tok(&Tok::Comma) {
                        continue;
                    }
                    break;
                }
            } else if self.eat_word(&["автоупорядочивание", "autoorder"]) {
                auto_order = true;
            } else if totals.is_none() && self.peek_word(&["итоги", "totals"]) {
                totals = Some(self.parse_totals()?);
            } else if self.eat_word(&["индексировать", "index"]) {
                // `ИНДЕКСИРОВАТЬ ПО <поля>` for temp tables is a modeled no-op.
                let _ = self.eat_word(&["по", "by"]);
                loop {
                    if matches!(self.peek(), Tok::Eof | Tok::Semicolon)
                        || self.peek_word(&["упорядочить", "order"])
                        || self.peek_word(&["автоупорядочивание", "autoorder"])
                        || self.peek_word(&["объединить", "union"])
                        || self.peek_word(&["итоги", "totals"])
                    {
                        break;
                    }
                    let _ = self.parse_expr()?;
                    if self.eat_tok(&Tok::Comma) {
                        continue;
                    }
                    break;
                }
            } else {
                break;
            }
        }
        query.order_by = order_by;
        query.auto_order = auto_order;
        query.totals = totals;
        Ok(query)
    }

    fn parse_totals(&mut self) -> Result<TotalsClause, QueryError> {
        self.advance(); // ИТОГИ / TOTALS
        let mut totals = TotalsClause::default();
        // Aggregate list up to ПО/BY (`ИТОГИ ПО ...` may omit aggregates).
        while !self.peek_word(&["по", "by"])
            && !matches!(self.peek(), Tok::Eof | Tok::Semicolon)
        {
            totals.aggregates.push(self.parse_expr()?);
            if self.eat_tok(&Tok::Comma) {
                continue;
            }
            break;
        }
        self.expect_word(&["по", "by"], "ПО/BY")?;
        loop {
            if self.eat_word(&["общие", "overall", "total"]) {
                totals.overall = true;
            } else if self.peek_word(&["упорядочить", "order"])
                || self.peek_word(&["автоупорядочивание", "autoorder"])
                || self.peek_word(&["объединить", "union"])
                || self.peek_word(&["итоги", "totals"])
                || matches!(self.peek(), Tok::Eof | Tok::Semicolon)
            {
                break;
            } else {
                match self.peek().clone() {
                    Tok::Ident(name) => {
                        self.advance();
                        let mut path = vec![name];
                        while self.eat_tok(&Tok::Dot) {
                            path.push(self.expect_ident("field name after '.'")?);
                        }
                        totals.groups.push(path.join("."));
                    }
                    other => {
                        return Err(QueryError::Syntax(format!(
                            "expected grouping field in ИТОГИ ПО, found {:?}",
                            other
                        )))
                    }
                }
                let _ = self.eat_word(&["иерархия", "hierarchy"]);
            }
            if self.eat_tok(&Tok::Comma) {
                continue;
            }
            break;
        }
        Ok(totals)
    }

    fn parse_select_no_order(&mut self) -> Result<Query, QueryError> {
        self.expect_word(&["выбрать", "select"], "ВЫБРАТЬ/SELECT")?;
        let mut distinct = false;
        let mut top = None;
        loop {
            if !distinct && self.eat_word(&["различные", "distinct"]) {
                distinct = true;
                continue;
            }
            // `ВЫБРАТЬ РАЗРЕШЕННЫЕ` is accepted as a modeled no-op.
            if self.eat_word(&["разрешенные", "allowed"]) {
                continue;
            }
            if top.is_none() && self.eat_word(&["первые", "top"]) {
                match self.advance() {
                    Tok::Number(n) if n >= 0.0 && n.fract() == 0.0 && n <= 1_000_000_000.0 => {
                        top = Some(n as usize);
                    }
                    other => {
                        return Err(QueryError::Syntax(format!(
                            "expected non-negative integer after TOP/ПЕРВЫЕ, found {:?}",
                            other
                        )))
                    }
                }
                continue;
            }
            break;
        }

        let mut select = Vec::new();
        loop {
            if self.eat_tok(&Tok::Star) {
                select.push(SelectItem::Star);
            } else if let Some(parts) = self.try_parse_qualified_star() {
                select.push(SelectItem::QualifiedStar(parts));
            } else {
                let expr = self.parse_expr()?;
                let alias = if self.eat_word(&["как", "as"]) {
                    Some(self.parse_alias_name()?)
                } else {
                    None
                };
                select.push(SelectItem::Expr { expr, alias });
            }
            if self.eat_tok(&Tok::Comma) {
                continue;
            }
            break;
        }

        let into = if self.eat_word(&["поместить", "into"]) {
            Some(self.parse_alias_name()?)
        } else {
            None
        };

        let source = if self.eat_word(&["из", "from"]) {
            self.parse_source_ref()?
        } else {
            // 1C allows a SELECT without a source (`ВЫБРАТЬ 1 КАК Х`) which
            // yields a single row. A synthetic source name is resolved by the
            // executor to that single empty row.
            SourceRef {
                path: vec![SELECT_WITHOUT_FROM.to_string()],
                args: Vec::new(),
                alias: None,
                subquery: None,
                param: None,
            }
        };

        let mut joins = Vec::new();
        self.parse_join_list(&mut joins)?;

        let where_expr = if self.eat_word(&["где", "where"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };

        let mut group_by = Vec::new();
        if self.eat_word(&["сгруппировать", "group"]) {
            self.expect_word(&["по", "by"], "ПО/BY")?;
            loop {
                group_by.push(self.parse_expr()?);
                if self.eat_tok(&Tok::Comma) {
                    continue;
                }
                break;
            }
        }
        let having = if self.eat_word(&["имеющие", "having"]) {
            Some(self.parse_expr()?)
        } else {
            None
        };

        Ok(Query {
            distinct,
            top,
            select,
            source,
            joins,
            where_expr,
            group_by,
            having,
            order_by: Vec::new(),
            auto_order: false,
            unions: Vec::new(),
            into,
            totals: None,
        })
    }

    fn parse_join_list(&mut self, joins: &mut Vec<JoinClause>) -> Result<(), QueryError> {
        loop {
            // Comma-separated source = cross join.
            if self.eat_tok(&Tok::Comma) {
                let join_source = self.parse_source_ref()?;
                let mut nested = Vec::new();
                self.parse_nested_join_groups(&mut nested)?;
                joins.push(JoinClause {
                    kind: JoinKind::Cross,
                    source: join_source,
                    on: None,
                });
                joins.extend(nested);
                continue;
            }
            // 1C join group `{ ... }`: its join clauses are flattened in
            // order into the result join list.
            if self.eat_tok(&Tok::LBrace) {
                self.parse_join_list(joins)?;
                if !self.eat_tok(&Tok::RBrace) {
                    return Err(QueryError::Syntax(
                        "expected '}' closing join group".into(),
                    ));
                }
                continue;
            }
            let kind = if self.eat_word(&["полное", "full"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Full
            } else if self.eat_word(&["левое", "left"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Left
            } else if self.eat_word(&["правое", "right"]) {
                let _ = self.eat_word(&["внешнее", "outer"]);
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Right
            } else if self.eat_word(&["внутреннее", "inner"]) {
                self.expect_word(&["соединение", "join"], "СОЕДИНЕНИЕ/JOIN")?;
                JoinKind::Inner
            } else if self.eat_word(&["соединение", "join"]) {
                JoinKind::Inner
            } else {
                break;
            };
            let join_source = self.parse_source_ref()?;
            let mut nested = Vec::new();
            self.parse_nested_join_groups(&mut nested)?;
            self.expect_word(&["по", "on"], "ПО/ON")?;
            let on = self.parse_expr()?;
            joins.push(JoinClause {
                kind,
                source: join_source,
                on: Some(on),
            });
            joins.extend(nested);
        }
        Ok(())
    }

    fn parse_nested_join_groups(
        &mut self,
        nested: &mut Vec<JoinClause>,
    ) -> Result<(), QueryError> {
        loop {
            if self.eat_tok(&Tok::LBrace) {
                self.parse_join_list(nested)?;
                if !self.eat_tok(&Tok::RBrace) {
                    return Err(QueryError::Syntax(
                        "expected '}' closing join group".into(),
                    ));
                }
                continue;
            }
            // 1C also allows a nested join chain without braces:
            // `JOIN A JOIN B ON ... ON ...` (the inner join's ON comes first).
            let starts_join = match self.peek() {
                Tok::Ident(word) => is_join_word(word),
                _ => false,
            };
            if starts_join {
                self.parse_join_list(nested)?;
            }
            break;
        }
        Ok(())
    }

    fn parse_source_ref(&mut self) -> Result<SourceRef, QueryError> {
        if self.eat_tok(&Tok::LParen) {
            let sub = self.parse()?;
            while self.eat_tok(&Tok::Semicolon) {}
            if !self.eat_tok(&Tok::RParen) {
                return Err(QueryError::Syntax(format!(
                    "expected ')' after subquery, found {:?}",
                    self.peek()
                )));
            }
            let alias = self.parse_source_alias()?;
            return Ok(SourceRef {
                path: Vec::new(),
                args: Vec::new(),
                alias,
                subquery: Some(Box::new(sub)),
                param: None,
            });
        }
        if let Tok::Param(name) = self.peek().clone() {
            self.advance();
            if self.eat_tok(&Tok::LParen) {
                return Err(QueryError::Unsupported(
                    "source arguments are not supported for a parameter table".into(),
                ));
            }
            let alias = self.parse_source_alias()?;
            return Ok(SourceRef {
                path: Vec::new(),
                args: Vec::new(),
                alias,
                subquery: None,
                param: Some(name),
            });
        }
        let mut path = vec![self.expect_ident("source table name")?];
        while self.eat_tok(&Tok::Dot) {
            path.push(self.expect_ident("name after '.'")?);
        }
        let mut args = Vec::new();
        if self.eat_tok(&Tok::LParen) {
            if !self.eat_tok(&Tok::RParen) {
                loop {
                    if matches!(self.peek(), Tok::Comma | Tok::RParen) {
                        args.push(None);
                    } else {
                        args.push(Some(self.parse_expr()?));
                    }
                    if self.eat_tok(&Tok::Comma) {
                        continue;
                    }
                    if !self.eat_tok(&Tok::RParen) {
                        return Err(QueryError::Syntax(format!(
                            "expected ')' in source arguments, found {:?}",
                            self.peek()
                        )));
                    }
                    break;
                }
            }
        }
        let alias = self.parse_source_alias()?;
        Ok(SourceRef {
            path,
            args,
            alias,
            subquery: None,
            param: None,
        })
    }

    fn parse_source_alias(&mut self) -> Result<Option<String>, QueryError> {
        if self.eat_word(&["как", "as"]) {
            Ok(Some(self.parse_alias_name()?))
        } else if let Tok::Ident(w) = self.peek().clone() {
            if !is_source_alias_stop(&w) {
                self.advance();
                Ok(Some(w))
            } else {
                Ok(None)
            }
        } else {
            Ok(None)
        }
    }

    fn parse_alias_name(&mut self) -> Result<String, QueryError> {
        match self.advance() {
            Tok::Ident(s) | Tok::Str(s) => Ok(s),
            other => Err(QueryError::Syntax(format!(
                "expected alias after AS/КАК, found {:?}",
                other
            ))),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, QueryError> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_and()?;
        while self.eat_word(&["или", "or"]) {
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_not()?;
        while self.eat_word(&["и", "and"]) {
            let right = self.parse_not()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Expr, QueryError> {
        if self.eat_word(&["не", "not"]) {
            let expr = self.parse_not()?;
            Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(expr),
            })
        } else {
            self.parse_comparison()
        }
    }

    fn parse_comparison(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Tok::Eq => BinOp::Eq,
                Tok::Ne => BinOp::Ne,
                Tok::Lt => BinOp::Lt,
                Tok::Gt => BinOp::Gt,
                Tok::Le => BinOp::Le,
                Tok::Ge => BinOp::Ge,
                _ => {
                    let negated = if self.peek_word(&["не", "not"]) {
                        let next_is_predicate = match self.tokens.get(self.pos + 1) {
                            Some(Tok::Ident(next)) => words_include(
                                next,
                                &[
                                    "в",
                                    "in",
                                    "между",
                                    "between",
                                    "подобно",
                                    "like",
                                    "ссылка",
                                    "ref",
                                ],
                            ),
                            _ => false,
                        };
                        if next_is_predicate {
                            self.advance();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if self.eat_word(&["в", "in"]) {
                        if !self.eat_tok(&Tok::LParen) {
                            return Err(QueryError::Syntax(format!(
                                "expected '(' after IN/В, found {:?}",
                                self.peek()
                            )));
                        }
                        let pred = if self.peek_word(&["выбрать", "select"]) {
                            let sub = self.parse()?;
                            while self.eat_tok(&Tok::Semicolon) {}
                            if !self.eat_tok(&Tok::RParen) {
                                return Err(QueryError::Syntax(format!(
                                    "expected ')' after subquery in IN/В, found {:?}",
                                    self.peek()
                                )));
                            }
                            Expr::InSubquery {
                                expr: Box::new(left),
                                query: Box::new(sub),
                            }
                        } else {
                            let mut list = Vec::new();
                            if !self.eat_tok(&Tok::RParen) {
                                loop {
                                    list.push(self.parse_expr()?);
                                    if self.eat_tok(&Tok::Comma) {
                                        continue;
                                    }
                                    if !self.eat_tok(&Tok::RParen) {
                                        return Err(QueryError::Syntax(format!(
                                            "expected ')' in IN/В list, found {:?}",
                                            self.peek()
                                        )));
                                    }
                                    break;
                                }
                            }
                            Expr::InList {
                                expr: Box::new(left),
                                list,
                            }
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if self.eat_word(&["ссылка", "refs"]) {
                        let type_expr = self.parse_additive()?;
                        left = Expr::Binary {
                            op: BinOp::Refs,
                            left: Box::new(left),
                            right: Box::new(type_expr),
                        };
                        continue;
                    }
                    if self.eat_word(&["между", "between"]) {
                        let low = self.parse_additive()?;
                        self.expect_word(&["и", "and"], "И/AND")?;
                        let high = self.parse_additive()?;
                        let pred = Expr::Between {
                            expr: Box::new(left),
                            low: Box::new(low),
                            high: Box::new(high),
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if self.eat_word(&["подобно", "like"]) {
                        let pattern = self.parse_additive()?;
                        let escape = if self.eat_word(&["спецсимвол", "escape"]) {
                            Some(Box::new(self.parse_additive()?))
                        } else {
                            None
                        };
                        let pred = Expr::Like {
                            expr: Box::new(left),
                            pattern: Box::new(pattern),
                            escape,
                        };
                        left = maybe_negate(pred, negated);
                        continue;
                    }
                    if negated {
                        return Err(QueryError::Syntax(
                            "expected IN/В, BETWEEN/МЕЖДУ or LIKE/ПОДОБНО after NOT/НЕ".into(),
                        ));
                    }
                    if self.eat_word(&["естьненулл", "естьнеnull", "isnotnull"]) {
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: true,
                        };
                        continue;
                    }
                    if self.eat_word(&["естьнулл", "естьnull", "isnull"]) {
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: false,
                        };
                        continue;
                    }
                    if self.peek_word(&["есть", "естьне", "is"]) {
                        let word = match self.advance() {
                            Tok::Ident(w) => w.to_lowercase(),
                            _ => unreachable!(),
                        };
                        let mut neg = word == "естьне";
                        if !neg && self.eat_word(&["не", "not"]) {
                            neg = true;
                        }
                        self.expect_word(&["null"], "NULL")?;
                        left = Expr::IsNull {
                            expr: Box::new(left),
                            negated: neg,
                        };
                        continue;
                    }
                    break;
                }
            };
            self.advance();
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, QueryError> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                _ => break,
            };
            self.advance();
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr, QueryError> {
        match self.peek() {
            Tok::Minus => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Neg,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            Tok::Plus => {
                self.advance();
                Ok(Expr::Unary {
                    op: UnOp::Pos,
                    expr: Box::new(self.parse_unary()?),
                })
            }
            _ => self.parse_primary(),
        }
    }

    /// Consumes `Alias.*` or `Alias.Nested.*` in a SELECT list and returns
    /// the qualifier path. Leaves the cursor untouched when the lookahead does
    /// not end with `.*`.
    fn try_parse_qualified_star(&mut self) -> Option<Vec<String>> {
        let mut i = self.pos;
        let mut parts = Vec::new();
        loop {
            match self.tokens.get(i) {
                Some(Tok::Ident(w)) => {
                    parts.push(w.clone());
                    i += 1;
                }
                _ => return None,
            }
            match self.tokens.get(i) {
                Some(Tok::Dot) => {
                    if matches!(self.tokens.get(i + 1), Some(Tok::Star)) {
                        self.pos = i + 2;
                        return Some(parts);
                    }
                    i += 1;
                }
                _ => return None,
            }
        }
    }

    fn parse_primary(&mut self) -> Result<Expr, QueryError> {
        let mut expr = self.parse_primary_atom()?;
        // Plain field paths already consume their dots in `parse_primary_atom`,
        // so the loop below only triggers after parenthesized expressions,
        // `ВЫРАЗИТЬ(...)`, function calls, etc.
        let mut path = Vec::new();
        while self.eat_tok(&Tok::Dot) {
            path.push(self.expect_ident("field name after '.'")?);
        }
        if !path.is_empty() {
            expr = Expr::Deref {
                expr: Box::new(expr),
                path,
            };
        }
        Ok(expr)
    }

    fn parse_primary_atom(&mut self) -> Result<Expr, QueryError> {
        match self.peek().clone() {
            Tok::Number(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Tok::Str(s) => {
                self.advance();
                Ok(Expr::Str(s))
            }
            Tok::DateLit(s) => {
                self.advance();
                Ok(Expr::DateLit(s))
            }
            Tok::Param(name) => {
                self.advance();
                Ok(Expr::Param(name))
            }
            Tok::LParen => {
                self.advance();
                let first = self.parse_expr()?;
                if self.eat_tok(&Tok::Comma) {
                    let mut items = vec![first];
                    loop {
                        items.push(self.parse_expr()?);
                        if self.eat_tok(&Tok::Comma) {
                            continue;
                        }
                        break;
                    }
                    if !self.eat_tok(&Tok::RParen) {
                        return Err(QueryError::Syntax(format!(
                            "expected ')' after tuple, found {:?}",
                            self.peek()
                        )));
                    }
                    return Ok(Expr::Tuple(items));
                }
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')', found {:?}",
                        self.peek()
                    )));
                }
                Ok(first)
            }
            Tok::Ident(word) => {
                let lower = word.to_lowercase();
                match lower.as_str() {
                    "истина" | "true" => {
                        self.advance();
                        Ok(Expr::Bool(true))
                    }
                    "ложь" | "false" => {
                        self.advance();
                        Ok(Expr::Bool(false))
                    }
                    "неопределено" | "undefined" => {
                        self.advance();
                        Ok(Expr::Undefined)
                    }
                    "null" => {
                        self.advance();
                        Ok(Expr::Null)
                    }
                    _ => {
                        if matches!(lower.as_str(), "выбор" | "case") {
                            return self.parse_case();
                        }
                        let followed_by_paren =
                            matches!(self.tokens.get(self.pos + 1), Some(Tok::LParen));
                        if followed_by_paren {
                            if matches!(lower.as_str(), "выразить" | "cast") {
                                return self.parse_cast();
                            }
                            if matches!(lower.as_str(), "значение" | "value") {
                                return self.parse_value_ref();
                            }
                            if let Some(func) = aggregate_func(&lower) {
                                let alias_scalar = matches!(
                                    lower.as_str(),
                                    "мин" | "min" | "макс" | "max"
                                ) && call_has_top_level_comma(&self.tokens, self.pos + 1);
                                if !alias_scalar {
                                self.advance();
                                self.advance(); // '('
                                if self.eat_tok(&Tok::RParen) {
                                    return Ok(Expr::Aggregate {
                                        func,
                                        arg: None,
                                        distinct: false,
                                    });
                                }
                                let distinct = self.eat_word(&["различные", "distinct"]);
                                if func == AggFunc::Count && self.eat_tok(&Tok::Star) {
                                    if !self.eat_tok(&Tok::RParen) {
                                        return Err(QueryError::Syntax(format!(
                                            "expected ')' after COUNT(*), found {:?}",
                                            self.peek()
                                        )));
                                    }
                                    return Ok(Expr::Aggregate {
                                        func,
                                        arg: None,
                                        distinct: false,
                                    });
                                }
                                let arg = self.parse_expr()?;
                                if !self.eat_tok(&Tok::RParen) {
                                    return Err(QueryError::Syntax(format!(
                                        "expected ')' after aggregate argument, found {:?}",
                                        self.peek()
                                    )));
                                }
                                return Ok(Expr::Aggregate {
                                    func,
                                    arg: Some(Box::new(arg)),
                                    distinct,
                                });
                                }
                            }
                            return self.parse_function_call(lower);
                        }
                        let mut path = vec![word];
                        self.advance();
                        while self.eat_tok(&Tok::Dot) {
                            path.push(self.expect_ident("field name after '.'")?);
                        }
                        Ok(Expr::Field(path))
                    }
                }
            }
            other => Err(QueryError::Syntax(format!(
                "unexpected token in expression: {:?}",
                other
            ))),
        }
    }

    fn parse_case(&mut self) -> Result<Expr, QueryError> {
        self.advance(); // ВЫБОР / CASE
        let operand = if self.peek_word(&["когда", "when"]) {
            None
        } else {
            Some(Box::new(self.parse_expr()?))
        };
        let mut whens = Vec::new();
        if !self.eat_word(&["когда", "when"]) {
            return Err(QueryError::Syntax(format!(
                "expected КОГДА/WHEN in ВЫБОР/CASE, found {:?}",
                self.peek()
            )));
        }
        loop {
            let cond = self.parse_expr()?;
            self.expect_word(&["тогда", "then"], "ТОГДА/THEN")?;
            let value = self.parse_expr()?;
            whens.push((cond, value));
            if self.eat_word(&["когда", "when"]) {
                continue;
            }
            break;
        }
        let else_expr = if self.eat_word(&["иначе", "else"]) {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        self.expect_word(&["конец", "end"], "КОНЕЦ/END")?;
        Ok(Expr::Case {
            operand,
            whens,
            else_expr,
        })
    }

    fn parse_cast(&mut self) -> Result<Expr, QueryError> {
        self.advance(); // ВЫРАЗИТЬ / CAST
        self.advance(); // '('
        let expr = self.parse_expr()?;
        self.expect_word(&["как", "as"], "КАК/AS")?;
        let mut type_name = String::new();
        let mut depth = 0usize;
        loop {
            match self.peek().clone() {
                Tok::RParen if depth == 0 => {
                    self.advance();
                    break;
                }
                Tok::LParen => {
                    depth += 1;
                    self.advance();
                    type_name.push('(');
                }
                Tok::RParen => {
                    depth = depth.saturating_sub(1);
                    self.advance();
                    type_name.push(')');
                }
                Tok::Eof => {
                    return Err(QueryError::Syntax(
                        "unterminated ВЫРАЗИТЬ/CAST expression".into(),
                    ))
                }
                Tok::Ident(s) => {
                    self.advance();
                    type_name.push_str(&s);
                }
                Tok::Number(n) => {
                    self.advance();
                    type_name.push_str(&format!("{}", n));
                }
                Tok::Comma => {
                    self.advance();
                    type_name.push_str(", ");
                }
                Tok::Dot => {
                    self.advance();
                    type_name.push('.');
                }
                other => {
                    self.advance();
                    type_name.push_str(&format!("{:?}", other));
                }
            }
        }
        Ok(Expr::Cast {
            expr: Box::new(expr),
            type_name: type_name.trim().to_string(),
        })
    }

    fn parse_value_ref(&mut self) -> Result<Expr, QueryError> {
        self.advance(); // ЗНАЧЕНИЕ / VALUE
        self.advance(); // '('
        match self.peek().clone() {
            Tok::Ident(_) => {
                let mut path = vec![self.expect_ident("value type name")?];
                while self.eat_tok(&Tok::Dot) {
                    path.push(self.expect_ident("name after '.'")?);
                }
                // Type parameters such as `Строка(100)` are skipped.
                if self.eat_tok(&Tok::LParen) {
                    let mut depth = 1usize;
                    while depth > 0 {
                        match self.advance() {
                            Tok::LParen => depth += 1,
                            Tok::RParen => depth -= 1,
                            Tok::Eof => {
                                return Err(QueryError::Syntax(
                                    "unterminated ЗНАЧЕНИЕ/VALUE expression".into(),
                                ))
                            }
                            _ => {}
                        }
                    }
                }
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')' after ЗНАЧЕНИЕ/VALUE, found {:?}",
                        self.peek()
                    )));
                }
                Ok(Expr::ValueRef(path))
            }
            _ => {
                let expr = self.parse_expr()?;
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')' after ЗНАЧЕНИЕ/VALUE, found {:?}",
                        self.peek()
                    )));
                }
                Ok(Expr::Func {
                    name: "значение".into(),
                    args: vec![expr],
                })
            }
        }
    }

    fn parse_function_call(&mut self, name: String) -> Result<Expr, QueryError> {
        self.advance(); // function name
        self.advance(); // '('
        let mut args = Vec::new();
        if !self.eat_tok(&Tok::RParen) {
            loop {
                args.push(self.parse_expr()?);
                if self.eat_tok(&Tok::Comma) {
                    continue;
                }
                if !self.eat_tok(&Tok::RParen) {
                    return Err(QueryError::Syntax(format!(
                        "expected ')' after arguments of {}, found {:?}",
                        name,
                        self.peek()
                    )));
                }
                break;
            }
        }
        Ok(Expr::Func {
            name: name.to_lowercase(),
            args,
        })
    }
}
