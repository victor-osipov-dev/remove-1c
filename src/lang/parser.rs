//! Recursive-descent parser for the 1C built-in language.

use super::ast::*;
use super::lexer::{tokenize, Kw, Tok, Token};
use std::collections::BTreeMap;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// Declaration line -> compilation directive of that routine.
    directives: BTreeMap<usize, RoutineDirective>,
    /// `Асинх`/`Async` marker seen before the next routine.
    pending_async: bool,
}

type PResult<T> = Result<T, String>;

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Parser {
            tokens,
            pos: 0,
            directives: BTreeMap::new(),
            pending_async: false,
        }
    }

    pub fn set_directives(&mut self, directives: BTreeMap<usize, RoutineDirective>) {
        self.directives = directives;
    }

    fn peek(&self) -> &Tok {
        &self.tokens[self.pos.min(self.tokens.len() - 1)].tok
    }

    fn line(&self) -> usize {
        self.tokens[self.pos.min(self.tokens.len() - 1)].line
    }

    fn advance(&mut self) -> &Tok {
        let i = self.pos.min(self.tokens.len() - 1);
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        &self.tokens[i].tok
    }

    fn eat(&mut self, tok: &Tok) -> bool {
        if self.peek() == tok {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, tok: &Tok) -> PResult<()> {
        if self.peek() == tok {
            self.advance();
            Ok(())
        } else {
            Err(format!(
                "line {}: expected {:?}, found {}",
                self.line(),
                tok,
                self.peek().describe()
            ))
        }
    }

    fn expect_ident(&mut self) -> PResult<String> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            other => Err(format!(
                "line {}: expected identifier, found {}",
                self.line(),
                other.describe()
            )),
        }
    }

    fn eat_kw(&mut self, kw: Kw) -> bool {
        if self.peek() == &Tok::Kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: Kw) -> PResult<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(format!(
                "line {}: expected {:?}, found {}",
                self.line(),
                kw,
                self.peek().describe()
            ))
        }
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek(), Tok::Eof)
    }

    // ---- Module -----------------------------------------------------------

    pub fn parse_module(&mut self) -> PResult<Module> {
        let mut module = Module::default();
        while !self.at_eof() {
            if self.eat(&Tok::Semicolon) {
                continue;
            }
            match self.peek() {
                Tok::Kw(Kw::Var) => {
                    self.advance();
                    let names = self.parse_var_names()?;
                    self.eat_kw(Kw::Export);
                    self.eat(&Tok::Semicolon);
                    // Only module-level vars are stored in the module header.
                    module.vars.extend(names);
                }
                Tok::Kw(Kw::Procedure) | Tok::Kw(Kw::Function) => {
                    let f = self.parse_function()?;
                    module.functions.push(f);
                }
                // `Асинх Процедура` / `Async Procedure`: the async marker is
                // accepted and ignored (execution is synchronous).
                Tok::Ident(w) if matches!(w.to_lowercase().as_str(), "асинх" | "async") => {
                    self.advance();
                    self.pending_async = true;
                }
                _ => {
                    let s = self.parse_stmt()?;
                    module.body.push(s);
                }
            }
        }
        Ok(module)
    }

    fn parse_name_list(&mut self) -> PResult<Vec<String>> {
        let mut names = vec![self.expect_ident()?];
        while self.eat(&Tok::Comma) {
            names.push(self.expect_ident()?);
        }
        Ok(names)
    }

    /// Variable declaration names; `Экспорт` may follow any name
    /// (`Перем А Экспорт, Б;` and `Перем А, Б Экспорт;` are both accepted).
    fn parse_var_names(&mut self) -> PResult<Vec<String>> {
        let mut names = Vec::new();
        loop {
            names.push(self.expect_ident()?);
            self.eat_kw(Kw::Export);
            if self.eat(&Tok::Comma) {
                continue;
            }
            break;
        }
        Ok(names)
    }

    fn parse_function(&mut self) -> PResult<FunctionDef> {
        let directive = self.directives.get(&self.line()).copied();
        let is_async = std::mem::take(&mut self.pending_async);
        let is_function = self.eat_kw(Kw::Function);
        if !is_function {
            self.expect_kw(Kw::Procedure)?;
        }
        let name = self.expect_ident()?;
        self.expect(&Tok::LParen)?;
        let mut params = Vec::new();
        let mut by_val = Vec::new();
        let mut defaults = Vec::new();
        if !self.eat(&Tok::RParen) {
            loop {
                by_val.push(self.eat_kw(Kw::Val));
                params.push(self.expect_ident()?);
                // Optional default value expression.
                let default = if self.eat(&Tok::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                defaults.push(default);
                if self.eat(&Tok::Comma) {
                    continue;
                }
                self.expect(&Tok::RParen)?;
                break;
            }
        }
        let exported = self.eat_kw(Kw::Export);
        let end_kw = if is_function {
            Kw::EndFunction
        } else {
            Kw::EndProcedure
        };
        let body = self.parse_block(&[Tok::Kw(end_kw)])?;
        self.expect_kw(end_kw)?;
        self.eat(&Tok::Semicolon);
        let _ = exported;
        let mut assigned_vars = Vec::new();
        Self::collect_assigned_vars_local(&body, &mut assigned_vars);
        Ok(FunctionDef {
            name,
            params,
            by_val,
            defaults,
            body,
            is_function,
            exported,
            is_async,
            directive,
            assigned_vars,
        })
    }

    fn collect_assigned_vars_local(stmts: &[Stmt], out: &mut Vec<String>) {
        use crate::lang::ast::{LValue, Stmt};
        for stmt in stmts {
            match stmt {
                Stmt::Located(_, inner) => {
                    Self::collect_assigned_vars_local(std::slice::from_ref(inner.as_ref()), out)
                }
                Stmt::VarDecl(names) => out.extend(names.iter().cloned()),
                Stmt::Assign { target, .. } => {
                    if let LValue::Var(name) = target {
                        out.push(name.clone());
                    }
                }
                Stmt::If {
                    branches,
                    else_branch,
                } => {
                    for (_, body) in branches {
                        Self::collect_assigned_vars_local(body, out);
                    }
                    Self::collect_assigned_vars_local(else_branch, out);
                }
                Stmt::While { body, .. } => {
                    Self::collect_assigned_vars_local(body, out)
                }
                Stmt::ForEach { var, body, .. } | Stmt::ForRange { var, body, .. } => {
                    out.push(var.clone());
                    Self::collect_assigned_vars_local(body, out);
                }
                Stmt::Try { body, handler } => {
                    Self::collect_assigned_vars_local(body, out);
                    Self::collect_assigned_vars_local(handler, out);
                }
                _ => {}
            }
        }
    }

    /// Parse statements until one of the terminator tokens is at the current position.
    fn parse_block(&mut self, terminators: &[Tok]) -> PResult<Vec<Stmt>> {
        let mut out = Vec::new();
        while !self.at_eof() && !terminators.contains(self.peek()) {
            if self.eat(&Tok::Semicolon) {
                continue;
            }
            out.push(self.parse_stmt()?);
        }
        Ok(out)
    }

    fn parse_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        Ok(Stmt::Located(line, Box::new(self.parse_stmt_inner()?)))
    }

    fn parse_stmt_inner(&mut self) -> PResult<Stmt> {
        if self.eat_kw(Kw::Var) {
            let names = self.parse_var_names()?;
            self.eat_kw(Kw::Export);
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::VarDecl(names));
        }
        if self.peek() == &Tok::Kw(Kw::If) {
            return self.parse_if();
        }
        if self.eat_kw(Kw::While) {
            let cond = self.parse_expr()?;
            self.expect_kw(Kw::Do)?;
            let body = self.parse_block(&[Tok::Kw(Kw::EndDo)])?;
            self.expect_kw(Kw::EndDo)?;
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::While { cond, body });
        }
        if self.eat_kw(Kw::For) {
            return self.parse_for();
        }
        if self.eat_kw(Kw::Return) {
            let value = if matches!(
                self.peek(),
                Tok::Semicolon
                    | Tok::Eof
                    | Tok::Kw(Kw::EndFunction)
                    | Tok::Kw(Kw::EndProcedure)
                    | Tok::Kw(Kw::EndIf)
                    | Tok::Kw(Kw::ElsIf)
                    | Tok::Kw(Kw::Else)
                    | Tok::Kw(Kw::EndDo)
                    | Tok::Kw(Kw::EndTry)
                    | Tok::Kw(Kw::Except)
            ) {
                None
            } else {
                Some(self.parse_expr()?)
            };
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Return(value));
        }
        if self.eat_kw(Kw::Break) {
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Break);
        }
        if self.eat_kw(Kw::Continue) {
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Continue);
        }
        if self.eat_kw(Kw::Try) {
            let body = self.parse_block(&[Tok::Kw(Kw::Except)])?;
            self.expect_kw(Kw::Except)?;
            let handler = self.parse_block(&[Tok::Kw(Kw::EndTry)])?;
            self.expect_kw(Kw::EndTry)?;
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Try { body, handler });
        }
        if self.eat_kw(Kw::Raise) {
            let args = if self.peek() == &Tok::LParen {
                // Extended form `ВызватьИсключение(Текст, Категория, ...)`
                // (or a parenthesized single expression) uses the same
                // argument list syntax as a call, including omitted arguments.
                self.parse_args()?
            } else if matches!(
                self.peek(),
                Tok::Semicolon
                    | Tok::Eof
                    | Tok::Kw(Kw::EndTry)
                    | Tok::Kw(Kw::Except)
                    | Tok::Kw(Kw::EndProcedure)
                    | Tok::Kw(Kw::EndFunction)
                    | Tok::Kw(Kw::EndIf)
                    | Tok::Kw(Kw::ElsIf)
                    | Tok::Kw(Kw::Else)
                    | Tok::Kw(Kw::EndDo)
            ) {
                Vec::new()
            } else {
                vec![self.parse_expr()?]
            };
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Raise(args));
        }

        // Assignment or expression statement. A leading postfix chain followed
        // by `=` is an assignment target; otherwise parse a full expression.
        let (expr, is_assign) = self.parse_assignable_expr()?;
        if is_assign {
            self.expect(&Tok::Assign)?;
            let target = self.expr_to_lvalue(expr)?;
            let value = self.parse_expr()?;
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::Assign { target, value });
        }
        self.eat(&Tok::Semicolon);
        Ok(Stmt::ExprStmt(expr))
    }

    fn parse_if(&mut self) -> PResult<Stmt> {
        self.expect_kw(Kw::If)?;
        let cond = self.parse_expr()?;
        self.expect_kw(Kw::Then)?;
        let mut branches = Vec::new();
        let body = self.parse_block(&[Tok::Kw(Kw::ElsIf), Tok::Kw(Kw::Else), Tok::Kw(Kw::EndIf)])?;
        branches.push((cond, body));
        while self.eat_kw(Kw::ElsIf) {
            let c = self.parse_expr()?;
            self.expect_kw(Kw::Then)?;
            let b = self.parse_block(&[Tok::Kw(Kw::ElsIf), Tok::Kw(Kw::Else), Tok::Kw(Kw::EndIf)])?;
            branches.push((c, b));
        }
        let else_branch = if self.eat_kw(Kw::Else) {
            self.parse_block(&[Tok::Kw(Kw::EndIf)])?
        } else {
            Vec::new()
        };
        self.expect_kw(Kw::EndIf)?;
        self.eat(&Tok::Semicolon);
        Ok(Stmt::If {
            branches,
            else_branch,
        })
    }

    fn parse_for(&mut self) -> PResult<Stmt> {
        if self.eat_kw(Kw::Each) {
            let var = self.expect_ident()?;
            self.expect_kw(Kw::In)?;
            let iter = self.parse_expr()?;
            self.expect_kw(Kw::Do)?;
            let body = self.parse_block(&[Tok::Kw(Kw::EndDo)])?;
            self.expect_kw(Kw::EndDo)?;
            self.eat(&Tok::Semicolon);
            return Ok(Stmt::ForEach { var, iter, body });
        }
        let var = self.expect_ident()?;
        self.expect(&Tok::Assign)?;
        let start = self.parse_expr()?;
        self.expect_kw(Kw::To)?;
        let end = self.parse_expr()?;
        self.expect_kw(Kw::Do)?;
        let body = self.parse_block(&[Tok::Kw(Kw::EndDo)])?;
        self.expect_kw(Kw::EndDo)?;
        self.eat(&Tok::Semicolon);
        Ok(Stmt::ForRange {
            var,
            start,
            end,
            body,
        })
    }

    fn expr_to_lvalue(&self, e: Expr) -> PResult<LValue> {
        match e {
            Expr::Var(name) => Ok(LValue::Var(name)),
            Expr::Field { target, name } => Ok(LValue::Field { target, name }),
            Expr::Index { target, index } => Ok(LValue::Index { target, index }),
            _ => Err(format!("line {}: expression is not assignable", self.line())),
        }
    }

    // ---- Expressions ------------------------------------------------------

    pub fn parse_expr(&mut self) -> PResult<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> PResult<Expr> {
        let mut left = self.parse_and()?;
        while self.eat_kw(Kw::Or) {
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> PResult<Expr> {
        let mut left = self.parse_not()?;
        while self.eat_kw(Kw::And) {
            let right = self.parse_not()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> PResult<Expr> {
        if self.eat_kw(Kw::Not) {
            let e = self.parse_not()?;
            Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(e),
            })
        } else {
            self.parse_comparison()
        }
    }

    fn parse_comparison(&mut self) -> PResult<Expr> {
        let mut left = self.parse_additive()?;
        loop {
            let op = match self.peek() {
                Tok::Assign => Some(BinOp::Eq),
                Tok::Ne => Some(BinOp::Ne),
                Tok::Lt => Some(BinOp::Lt),
                Tok::Gt => Some(BinOp::Gt),
                Tok::Le => Some(BinOp::Le),
                Tok::Ge => Some(BinOp::Ge),
                _ => None,
            };
            let Some(op) = op else { break };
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

    fn parse_additive(&mut self) -> PResult<Expr> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => Some(BinOp::Add),
                Tok::Minus => Some(BinOp::Sub),
                _ => None,
            };
            let Some(op) = op else { break };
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

    fn parse_multiplicative(&mut self) -> PResult<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => Some(BinOp::Mul),
                Tok::Slash => Some(BinOp::Div),
                Tok::Percent => Some(BinOp::Mod),
                _ => None,
            };
            let Some(op) = op else { break };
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

    fn parse_unary(&mut self) -> PResult<Expr> {
        if let Tok::Ident(word) = self.peek() {
            if matches!(word.to_lowercase().as_str(), "ждать" | "await") {
                self.advance();
                let inner = self.parse_unary()?;
                return Ok(Expr::Await(Box::new(inner)));
            }
        }
        match self.peek() {
            Tok::Minus => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnOp::Neg,
                    expr: Box::new(e),
                })
            }
            Tok::Plus => {
                self.advance();
                let e = self.parse_unary()?;
                Ok(Expr::Unary {
                    op: UnOp::Pos,
                    expr: Box::new(e),
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_args(&mut self) -> PResult<Vec<Expr>> {
        self.expect(&Tok::LParen)?;
        let mut args = Vec::new();
        if self.eat(&Tok::RParen) {
            return Ok(args);
        }
        loop {
            // Omitted arguments (`Ф(А, , В)` / `Ф(, А)`): represented as
            // `Неопределено` so the interpreter can apply defaults/undefined.
            if self.peek() == &Tok::Comma {
                self.advance();
                args.push(Expr::Undefined);
                if self.eat(&Tok::RParen) {
                    break;
                }
                continue;
            }
            args.push(self.parse_expr()?);
            if self.eat(&Tok::Comma) {
                if self.eat(&Tok::RParen) {
                    args.push(Expr::Undefined);
                    break;
                }
                continue;
            }
            self.expect(&Tok::RParen)?;
            break;
        }
        Ok(args)
    }

    fn parse_postfix(&mut self) -> PResult<Expr> {
        let mut e = self.parse_primary()?;
        loop {
            if self.eat(&Tok::Dot) {
                let name = self.expect_member_name()?;
                if self.peek() == &Tok::LParen {
                    let args = self.parse_args()?;
                    e = Expr::Method {
                        target: Box::new(e),
                        name,
                        args,
                    };
                } else {
                    e = Expr::Field {
                        target: Box::new(e),
                        name,
                    };
                }
            } else if self.eat(&Tok::LBracket) {
                let index = self.parse_expr()?;
                self.expect(&Tok::RBracket)?;
                e = Expr::Index {
                    target: Box::new(e),
                    index: Box::new(index),
                };
            } else if self.peek() == &Tok::LParen {
                match e {
                    Expr::Var(name) => {
                        let args = self.parse_args()?;
                        e = Expr::Call { name, args };
                    }
                    other => {
                        e = other;
                        break;
                    }
                }
            } else {
                break;
            }
        }
        Ok(e)
    }

    /// Member names after `.` may coincide with keywords (e.g. a structure key
    /// or property named like a keyword); accept identifiers and keyword words.
    fn expect_member_name(&mut self) -> PResult<String> {
        match self.peek().clone() {
            Tok::Ident(s) => {
                self.advance();
                Ok(s)
            }
            Tok::Kw(_) => {
                // Recover the source spelling for keyword tokens.
                let desc = match self.peek() {
                    Tok::Kw(k) => keyword_to_member(*k),
                    _ => unreachable!(),
                };
                self.advance();
                Ok(desc.to_string())
            }
            other => Err(format!(
                "line {}: expected member name, found {}",
                self.line(),
                other.describe()
            )),
        }
    }

    fn parse_primary(&mut self) -> PResult<Expr> {
        match self.peek().clone() {
            Tok::Number(n) => {
                self.advance();
                Ok(Expr::Number(n))
            }
            Tok::Str(mut s) => {
                self.advance();
                // Adjacent string literals are implicitly concatenated in BSL
                // (multi-line string literals split across source lines).
                while let Tok::Str(more) = self.peek().clone() {
                    self.advance();
                    s.push_str(&more);
                }
                Ok(Expr::Str(s))
            }
            Tok::DateLit(s) => {
                self.advance();
                Ok(Expr::DateLit(s))
            }
            Tok::Kw(Kw::True) => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Tok::Kw(Kw::False) => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Tok::Kw(Kw::Undefined) => {
                self.advance();
                Ok(Expr::Undefined)
            }
            Tok::Kw(Kw::Null) => {
                self.advance();
                Ok(Expr::Null)
            }
            Tok::Kw(Kw::New) => {
                self.advance();
                let type_name = match self.peek().clone() {
                    Tok::Ident(name) => {
                        self.advance();
                        name
                    }
                    _ => String::new(),
                };
                let args = if self.peek() == &Tok::LParen {
                    self.parse_args()?
                } else {
                    Vec::new()
                };
                Ok(Expr::New { type_name, args })
            }
            Tok::Question => self.parse_ternary(),
            Tok::Ident(name) => {
                self.advance();
                Ok(Expr::Var(name))
            }
            Tok::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            other => Err(format!(
                "line {}: unexpected {} in expression",
                self.line(),
                other.describe()
            )),
        }
    }

    /// Parses `?(Условие, Да, Нет)`. A comma-decimal number token such as
    /// `0,2` is ambiguous: in `?(Х = 0,0, Y)` the comma separates arguments
    /// rather than being a decimal separator. We collect the parenthesized
    /// token range, count top-level commas and, when fewer than two are
    /// present, split comma-decimal number tokens until three arguments parse.
    fn parse_ternary(&mut self) -> PResult<Expr> {
        self.advance(); // `?`
        self.expect(&Tok::LParen)?;
        let start = self.pos;
        let mut depth = 0i32;
        let mut end = None;
        for idx in start..self.tokens.len() {
            match self.tokens[idx].tok {
                Tok::LParen => depth += 1,
                Tok::RParen => {
                    if depth == 0 {
                        end = Some(idx);
                        break;
                    }
                    depth -= 1;
                }
                _ => {}
            }
        }
        let end = end.ok_or_else(|| {
            format!(
                "line {}: expected RParen in conditional expression",
                self.line()
            )
        })?;
        let inner = self.tokens[start..end].to_vec();
        let (cond, then_expr, else_expr) = parse_ternary_parts(&inner)?;
        self.pos = end + 1;
        Ok(Expr::Ternary {
            cond: Box::new(cond),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
        })
    }
}

fn parse_ternary_parts(tokens: &[Token]) -> PResult<(Expr, Expr, Expr)> {
    // Count top-level commas.
    let mut depth = 0i32;
    let mut comma_count = 0usize;
    let mut candidates: Vec<usize> = Vec::new();
    for (idx, t) in tokens.iter().enumerate() {
        match &t.tok {
            Tok::LParen | Tok::LBracket => depth += 1,
            Tok::RParen | Tok::RBracket => depth -= 1,
            Tok::Comma if depth == 0 => comma_count += 1,
            Tok::Number(_) if depth == 0 && t.comma_raw.is_some() => candidates.push(idx),
            _ => {}
        }
    }
    if comma_count == 2 {
        return parse_ternary_slice(tokens);
    }
    if comma_count < 2 {
        let need = 2 - comma_count;
        if candidates.len() >= need {
            // Try splitting `need` candidates (usually one).
            let combos = choose_subsets(&candidates, need);
            let mut last_err = None;
            for combo in combos {
                let mut split: Vec<Token> = Vec::with_capacity(tokens.len() + need);
                for (idx, t) in tokens.iter().enumerate() {
                    if combo.contains(&idx) {
                        if let Some(raw) = &t.comma_raw {
                            if let Some((left, right)) = raw.split_once(',') {
                                if let (Ok(lv), Ok(rv)) =
                                    (left.parse::<f64>(), right.parse::<f64>())
                                {
                                    split.push(Token {
                                        tok: Tok::Number(lv),
                                        line: t.line,
                                        col: t.col,
                                        comma_raw: None,
                                    });
                                    split.push(Token {
                                        tok: Tok::Comma,
                                        line: t.line,
                                        col: t.col,
                                        comma_raw: None,
                                    });
                                    split.push(Token {
                                        tok: Tok::Number(rv),
                                        line: t.line,
                                        col: t.col,
                                        comma_raw: None,
                                    });
                                    continue;
                                }
                            }
                        }
                    }
                    split.push(t.clone());
                }
                match parse_ternary_slice(&split) {
                    Ok(v) => return Ok(v),
                    Err(e) => last_err = Some(e),
                }
            }
            if let Some(e) = last_err {
                return Err(e);
            }
        }
    }
    parse_ternary_slice(tokens)
}

fn choose_subsets(items: &[usize], k: usize) -> Vec<Vec<usize>> {
    fn rec(items: &[usize], start: usize, k: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if k == 0 {
            out.push(cur.clone());
            return;
        }
        for i in start..items.len() {
            cur.push(items[i]);
            rec(items, i + 1, k - 1, cur, out);
            cur.pop();
        }
    }
    let mut out = Vec::new();
    let mut cur = Vec::new();
    rec(items, 0, k, &mut cur, &mut out);
    out
}

fn parse_ternary_slice(tokens: &[Token]) -> PResult<(Expr, Expr, Expr)> {
    let line = tokens
        .last()
        .map(|t| t.line)
        .or_else(|| tokens.first().map(|t| t.line))
        .unwrap_or(1);
    let mut toks = tokens.to_vec();
    toks.push(Token {
        tok: Tok::Eof,
        line,
        col: 1,
        comma_raw: None,
    });
    let mut p = Parser::new(toks);
    let cond = p.parse_expr()?;
    p.expect(&Tok::Comma)?;
    let then_expr = p.parse_expr()?;
    p.expect(&Tok::Comma)?;
    let else_expr = p.parse_expr()?;
    if !p.at_eof() {
        return Err(format!(
            "line {}: unexpected {} in conditional expression",
            p.line(),
            p.peek().describe()
        ));
    }
    Ok((cond, then_expr, else_expr))
}

fn keyword_to_member(kw: Kw) -> &'static str {
    match kw {
        Kw::Var => "Var",
        Kw::Procedure => "Procedure",
        Kw::EndProcedure => "EndProcedure",
        Kw::Function => "Function",
        Kw::EndFunction => "EndFunction",
        Kw::If => "If",
        Kw::Then => "Then",
        Kw::ElsIf => "ElsIf",
        Kw::Else => "Else",
        Kw::EndIf => "EndIf",
        Kw::While => "While",
        Kw::Do => "Do",
        Kw::EndDo => "EndDo",
        Kw::For => "For",
        Kw::Each => "Each",
        Kw::In => "In",
        Kw::To => "To",
        Kw::Return => "Return",
        Kw::Break => "Break",
        Kw::Continue => "Continue",
        Kw::Try => "Try",
        Kw::Except => "Except",
        Kw::EndTry => "EndTry",
        Kw::Raise => "Raise",
        Kw::New => "New",
        Kw::True => "True",
        Kw::False => "False",
        Kw::Undefined => "Undefined",
        Kw::Null => "Null",
        Kw::And => "And",
        Kw::Or => "Or",
        Kw::Not => "Not",
        Kw::Val => "Val",
        Kw::Export => "Export",
    }
}

/// Assignment-aware statement parser needs the left side parsed without
/// consuming `=` as a comparison. `parse_stmt` uses `parse_expr`; we handle the
/// ambiguity by checking in `parse_comparison`: `=` is NOT consumed there. To
/// keep comparisons working (e.g. `Если А = 1 Тогда`), the comparison parser
/// consumes `=`; therefore statement-level parsing must first try assignment.
/// The `Parser` overrides this in `parse_stmt` by scanning: see `parse_stmt_expr`.
impl Parser {
    /// Parse the leading expression of a statement, stopping before an
    /// assignment `=` if the expression is assignable.
    fn parse_assignable_expr(&mut self) -> PResult<(Expr, bool)> {
        // Save position; try to parse a primary/postfix chain only. If the next
        // token is `=`, it's an assignment target.
        let save = self.pos;
        let e = self.parse_postfix();
        if let Ok(expr) = e {
            if self.peek() == &Tok::Assign && matches!(expr, Expr::Var(_) | Expr::Field { .. } | Expr::Index { .. }) {
                return Ok((expr, true));
            }
        }
        self.pos = save;
        let e = self.parse_expr()?;
        Ok((e, false))
    }
}

/// Parse a whole module from source text.
pub fn parse_module(src: &str) -> Result<Module, String> {
    parse_module_with_context(src, &super::lexer::PreprocContext::default())
}

/// Parse a module with an explicit preprocessor context (server / client
/// compilation flags). Used by the interpreter to load common modules that
/// contain both server and client branches.
pub fn parse_module_with_context(
    src: &str,
    ctx: &super::lexer::PreprocContext,
) -> Result<Module, String> {
    let processed = super::lexer::preprocess(src, ctx);
    let tokens = super::lexer::tokenize(&processed).map_err(|(m, l, c)| format!("{}:{}: {}", l, c, m))?;
    let mut p = Parser::new(tokens);
    p.set_directives(directive_map(&processed));
    p.parse_module()
}

/// Parses a single 1C expression (used for conditional breakpoints).
pub fn parse_expression(src: &str) -> Result<Expr, String> {
    let tokens = tokenize(src).map_err(|(m, l, c)| format!("{}:{}: {}", l, c, m))?;
    let mut p = Parser::new(tokens);
    p.parse_expr()
}

/// Maps routine declaration lines to the compilation directive above them.
fn directive_map(src: &str) -> BTreeMap<usize, RoutineDirective> {
    let mut map = BTreeMap::new();
    let mut pending = None;
    for (index, raw) in src.lines().enumerate() {
        let line = index + 1;
        if let Some(directive) = RoutineDirective::from_directive_line(raw) {
            pending = Some(directive);
            continue;
        }
        let mut words = raw.trim().split_whitespace();
        let mut first = words.next().unwrap_or("").to_lowercase();
        if first == "асинх" || first == "async" {
            first = words.next().unwrap_or("").to_lowercase();
        }
        match first.as_str() {
            "процедура" | "procedure" | "функция" | "function" => {
                if let Some(directive) = pending.take() {
                    map.insert(line, directive);
                }
            }
            "конецпроцедуры" | "endprocedure" | "конецфункции" | "endfunction" => pending = None,
            _ => {}
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_module_with_function_and_if() {
        let m = parse_module(
            "Перем Счетчик;\nФункция Удвоить(Х)\n Если Х > 0 Тогда\n Возврат Х * 2;\n Иначе\n Возврат 0;\n КонецЕсли;\nКонецФункции",
        )
        .unwrap();
        assert_eq!(m.vars, vec!["Счетчик".to_string()]);
        assert_eq!(m.functions.len(), 1);
        assert_eq!(m.functions[0].name, "Удвоить");
        assert_eq!(m.functions[0].params, vec!["Х".to_string()]);
    }

    #[test]
    fn parses_assignment_and_comparison() {
        let m = parse_module("А = 1;\nЕсли А = 1 Тогда\nБ = А + 2;\nКонецЕсли;").unwrap();
        assert_eq!(m.body.len(), 2);
    }
}
