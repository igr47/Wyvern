//! CREATE / DROP / ALTER TABLE.

use crate::batch::Scope;
use crate::bail;
use crate::bind::Binder;
use crate::cast::{cast_column, cast_value, to_storage};
use crate::ctx::Ctx;
use crate::error::{EngineError, Result};
use crate::eval::eval_const;
use crate::io::CsvFile;
use crate::result::Output;
use crate::{Engine, Loc};
use wyvern_parse::ast::*;
use wyvern_storage::{Column, DataType, Field, Schema, Table, Value};

/// Evaluate a constant expression (DEFAULT values).
pub(crate) fn const_value(ctx: &Ctx, e: &Expr, ty: DataType) -> Result<Value> {
    let scope = Scope::default();
    let b = Binder { ctx, scope: &scope, repl: &[], src_map: None }.bind(e)?;
    cast_value(eval_const(&b.e)?, ty)
}

pub(crate) fn field_from_def(ctx: &Ctx, d: &ColumnDef) -> Result<Field> {
    let ty = to_storage(d.ty);
    let mut f = Field::new(d.name, ty);
    for c in &d.constraints {
        match c {
            ColumnConstraint::PrimaryKey => {
                f.primary_key = true;
                f.nullable = false;
            }
            ColumnConstraint::NotNull => f.nullable = false,
            ColumnConstraint::Null => f.nullable = true,
            ColumnConstraint::Unique => f.unique = true,
            ColumnConstraint::AutoIncrement => {
                if ty.canonical() != DataType::Int {
                    bail!("AUTO_INCREMENT column `{}` must be an integer type", d.name);
                }
                f.auto_increment = true;
            }
            ColumnConstraint::Default(e) => f.default = Some(const_value(ctx, e, ty)?),
            ColumnConstraint::Check(_) => bail!("CHECK constraints are not supported yet"),
        }
    }
    Ok(f)
}

fn schema_from_defs(ctx: &Ctx, defs: &[ColumnDef]) -> Result<Schema> {
    let mut fields: Vec<Field> = Vec::with_capacity(defs.len());
    for d in defs {
        if fields.iter().any(|f| f.name.eq_ignore_ascii_case(d.name)) {
            bail!("duplicate column name `{}`", d.name);
        }
        fields.push(field_from_def(ctx, d)?);
    }
    Ok(Schema::new(fields))
}

fn kind_of(k: wyvern_parse::ast::TableKind) -> wyvern_storage::TableKind {
    use wyvern_parse::ast::TableKind as P;
    match k {
        P::Persistent => wyvern_storage::TableKind::Persistent,
        P::InMemory => wyvern_storage::TableKind::InMemory,
        P::Temporary => wyvern_storage::TableKind::Temporary,
    }
}

/// `Table::rewrite` / `transform` take storage-level closures; this carries engine errors through.
pub(crate) fn lift<T>(
    run: impl FnOnce(&mut Option<EngineError>) -> wyvern_storage::Result<T>,
) -> Result<T> {
    let mut err = None;
    match run(&mut err) {
        Ok(v) => Ok(v),
        Err(e) => Err(err.unwrap_or(EngineError::Storage(e))),
    }
}

impl Engine {
    pub(crate) fn create_table(&mut self, ct: &CreateTable) -> Result<Output> {
        let name = ct.name.name;
        let kind = kind_of(ct.kind);
        let loc = if ct.kind == wyvern_parse::ast::TableKind::Temporary {
            Loc::Temp
        } else {
            let db = ct.name.schema.map(str::to_string).unwrap_or_else(|| self.session.current_db.clone());
            let Some(d) = self.storage.database(&db) else { bail!("database `{db}` not found") };
            Loc::Db(d.name.clone())
        };
        let existing = match &loc {
            Loc::Temp => self.session.temp.contains_key(&name.to_ascii_lowercase()),
            Loc::Db(d) => self.storage.database(d).is_some_and(|d| d.table(name).is_some()),
        };
        if existing {
            if ct.if_not_exists {
                return Ok(Output::Done { message: format!("table `{name}` already exists"), affected: 0 });
            }
            if !ct.or_replace {
                bail!("table `{name}` already exists");
            }
        }

        // Build schema and (optionally) initial data, all before touching storage.
        let ctx = self.ctx();
        let mut chunks: Vec<Vec<Column>> = Vec::new();
        let schema = match &ct.body {
            TableBody::Columns(defs) => schema_from_defs(&ctx, defs)?,
            TableBody::File(spec) => {
                let csv = CsvFile::open(spec)?;
                let types = csv.infer_types()?;
                let schema = Schema::new(csv.names.iter().zip(&types).map(|(n, t)| Field::new(n.clone(), *t)).collect());
                for c in csv.chunks(types)? {
                    chunks.push(c?);
                }
                schema
            }
            TableBody::Query(q) => {
                let rs = crate::select::execute_select(&ctx, q)?;
                let mut fields: Vec<Field> = Vec::new();
                for (n, t) in rs.names.iter().zip(&rs.types) {
                    let mut name = n.clone();
                    while fields.iter().any(|f| f.name.eq_ignore_ascii_case(&name)) {
                        name.push('_');
                    }
                    fields.push(Field::new(name, *t));
                }
                chunks.push(rs.columns.iter().map(|c| (**c).clone()).collect());
                Schema::new(fields)
            }
        };
        let base = match &loc {
            Loc::Temp => self.storage.database(&self.session.current_db),
            Loc::Db(d) => self.storage.database(d),
        }
        .ok_or_else(|| EngineError::msg("no database available"))?
        .new_table(name, kind, schema);

        let mut table = base;
        let mut rows = 0;
        for c in chunks {
            rows += c.first().map_or(0, |c| c.len());
            table = table.append(c)?;
        }
        if existing {
            self.remove(&loc, name)?;
        }
        self.put(&loc, table)?;
        Ok(Output::Done { message: format!("created table `{name}` ({rows} rows)"), affected: rows })
    }

    pub(crate) fn drop_tables(&mut self, names: &[ObjectName], if_exists: bool) -> Result<Output> {
        let mut dropped = 0;
        for n in names {
            match self.locate(n)? {
                Some((loc, t)) => {
                    self.remove(&loc, &t.name)?;
                    dropped += 1;
                }
                None if if_exists => {}
                None => bail!("table `{}` not found", n.name),
            }
        }
        Ok(Output::Done { message: format!("dropped {dropped} table(s)"), affected: dropped })
    }

    pub(crate) fn alter_table(&mut self, a: &AlterTable) -> Result<Output> {
        let (loc, orig) = self.locate_required(&a.table)?;
        let mut t: Table = (*orig).clone();
        let mut new_name: Option<String> = None;
        for action in &a.actions {
            match action {
                AlterAction::AddColumn(def) => {
                    if t.schema.index_of(def.name).is_some() {
                        bail!("column `{}` already exists", def.name);
                    }
                    let f = field_from_def(&self.ctx(), def)?;
                    if !f.nullable && f.default.is_none() && !f.auto_increment && t.row_count() > 0 {
                        bail!("cannot add NOT NULL column `{}` without a DEFAULT to a non-empty table", def.name);
                    }
                    let mut schema = t.schema.clone();
                    schema.fields.push(f.clone());
                    let fill = f.default.clone().unwrap_or(Value::Null);
                    let dtype = f.dtype;
                    t = lift(|err| {
                        t.transform(schema, |cols, rows| {
                            let mut v: Vec<Column> = cols.iter().map(|c| (**c).clone()).collect();
                            match Column::constant(dtype, &fill, rows) {
                                Ok(c) => {
                                    v.push(c);
                                    Ok(v)
                                }
                                Err(e) => {
                                    *err = Some(EngineError::msg(e));
                                    Err(wyvern_storage::StorageError::Invalid("aborted".into()))
                                }
                            }
                        })
                    })?;
                }
                AlterAction::DropColumn { name, if_exists } => match t.schema.index_of(name) {
                    Some(_) if t.schema.len() == 1 => bail!("cannot drop the only column of a table"),
                    Some(i) => t = t.drop_column(i),
                    None if *if_exists => {}
                    None => bail!("column `{name}` not found"),
                },
                AlterAction::RenameColumn { from, to } => {
                    let Some(i) = t.schema.index_of(from) else { bail!("column `{from}` not found") };
                    if t.schema.index_of(to).is_some_and(|j| j != i) {
                        bail!("column `{to}` already exists");
                    }
                    let mut schema = t.schema.clone();
                    schema.fields[i].name = to.to_string();
                    t = t.with_schema(schema);
                }
                AlterAction::RenameTable(n) => new_name = Some(n.to_string()),
                AlterAction::ModifyColumn { name, ty } => {
                    let Some(i) = t.schema.index_of(name) else { bail!("column `{name}` not found") };
                    let ty = to_storage(*ty);
                    let mut schema = t.schema.clone();
                    schema.fields[i].dtype = ty;
                    schema.fields[i].default = match schema.fields[i].default.clone() {
                        Some(d) => Some(cast_value(d, ty)?),
                        None => None,
                    };
                    t = lift(|err| {
                        t.transform(schema, |cols, _| {
                            let mut v: Vec<Column> = cols.iter().map(|c| (**c).clone()).collect();
                            match cast_column(&cols[i], ty) {
                                Ok(c) => {
                                    v[i] = c;
                                    Ok(v)
                                }
                                Err(e) => {
                                    *err = Some(e);
                                    Err(wyvern_storage::StorageError::Invalid("aborted".into()))
                                }
                            }
                        })
                    })?;
                }
            }
        }
        match new_name {
            Some(n) => {
                if self.locate(&ObjectName { schema: a.table.schema, name: &n })?.is_some() {
                    bail!("table `{n}` already exists");
                }
                self.remove(&loc, &orig.name)?;
                self.put(&loc, t.renamed(n))?;
            }
            None => self.put(&loc, t)?,
        }
        Ok(Output::Done { message: format!("altered table `{}`", a.table.name), affected: 0 })
    }
}

