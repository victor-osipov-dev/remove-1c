//! W26-6 differential/regression battery for the query engine.
//!
//! Expected values follow real 1C 8.3 behavior documented in the project
//! notes (W20/W22/W23/W24 COM verifications) and local regression fixtures.
//! On the W26 host the 1C COM connector is not registered (only the training
//! `1cv8t` install is present), so cases that were not directly probed in
//! earlier COM runs are marked as modeled/regression expectations.

use super::tests::{
    accounting_db, add_rate, calculation_db, db_with_currency_register, demo_db, params,
    raw_db,
};
use super::{execute, QueryError};
use crate::core::{Movement, Ref, RowMap, Value};

fn ref_nom(code: &str) -> Value {
    Value::Ref(Ref::new("Номенклатура", code))
}

fn ref_doc(number: &str) -> Value {
    Value::Ref(Ref::new("Заказы", number))
}

fn ref_acc(byte: u8) -> Value {
    Value::Ref(Ref::new("Acc43", &format!("{:02x}", byte).repeat(16)))
}

// ---------------------------------------------------------------------------
// Accumulation registers: balances, turnovers, balances-and-turnovers and
// periodicity of `ОстаткиИОбороты`.
// ---------------------------------------------------------------------------

#[test]
fn w26_accumulation_balances_turnovers_and_standard_fields() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();
    let nom1 = ref_nom("000000001");
    let nom2 = ref_nom("000000002");

    // Direct register read exposes standard record fields in 1C order-ish
    // (verified against COM in W24-B: Период/Регистратор/НомерСтроки/Активность)
    // and keeps positive resource values plus ВидДвижения.
    let direct = execute(
        &db,
        "ВЫБРАТЬ Период, Регистратор, НомерСтроки, Активность, Номенклатура, Количество \
         ИЗ РегистрНакопления.ОстаткиТоваров УПОРЯДОЧИТЬ ПО Период, НомерСтроки",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        direct.columns,
        vec![
            "Период",
            "Регистратор",
            "НомерСтроки",
            "Активность",
            "Номенклатура",
            "Количество"
        ]
    );
    assert_eq!(direct.rows.len(), 3);
    assert_eq!(direct.rows[0][1], ref_doc("00000001"));
    assert_eq!(direct.rows[0][2], Value::Number(1.0));
    assert_eq!(direct.rows[0][3], Value::Bool(true));
    assert_eq!(direct.rows[0][4], nom1);
    assert_eq!(direct.rows[0][5], Value::Number(2.0));
    // `ВидДвижения` is exposed and compares equal to the built-in enum value.
    let kinds = execute(
        &db,
        "ВЫБРАТЬ НомерСтроки, ВидДвижения КАК Вид \
         ИЗ РегистрНакопления.ОстаткиТоваров \
         ГДЕ ВидДвижения = ЗНАЧЕНИЕ(ВидДвиженияНакопления.Приход) \
         УПОРЯДОЧИТЬ ПО НомерСтроки",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(kinds.rows.len(), 3);
    assert_eq!(
        kinds.rows[0][1],
        Value::Ref(Ref::new("ВидДвиженияНакопления", "Приход"))
    );
    assert_eq!(
        direct.rows[1][0],
        Value::Date("02.01.2027 10:00:00".into())
    );
    assert_eq!(direct.rows[1][1], ref_doc("00000002"));

    // Остатки: net signed balance (income +, expense -) up to the bound.
    // doc1 is dated 31.12.2026 23:00, so '20270101' is the first bound that
    // includes it (bounds are inclusive to the second).
    let bal_jan1 = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество, КоличествоОстаток \
         ИЗ ОстаткиТоваров.Остатки('20270101') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal_jan1.rows,
        vec![vec![nom1.clone(), Value::Number(2.0), Value::Number(2.0)]]
    );

    let bal_jan = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество ИЗ ОстаткиТоваров.Остатки('20270131') \
         УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal_jan.rows,
        vec![
            vec![nom1.clone(), Value::Number(4.0)],
            vec![nom2.clone(), Value::Number(4.0)],
        ]
    );

    // Обороты: income/expense components plus net turnover aliases.
    let turn_jan = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, Количество КАК Нетто, КоличествоОборот КАК Оборот, \
         КоличествоПриход КАК Приход, КоличествоРасход КАК Расход \
         ИЗ ОстаткиТоваров.Обороты('20270101', '20270131') УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        turn_jan.rows,
        vec![
            vec![
                nom1.clone(),
                Value::Number(2.0),
                Value::Number(2.0),
                Value::Number(2.0),
                Value::Number(0.0),
            ],
            vec![
                nom2.clone(),
                Value::Number(4.0),
                Value::Number(4.0),
                Value::Number(4.0),
                Value::Number(0.0),
            ],
        ]
    );

    // ОстаткиИОбороты without periodicity (W23-B COM-verified shape).
    let both = execute(
        &db,
        "ВЫБРАТЬ Номенклатура, КоличествоНачальныйОстаток, КоличествоКонечныйОстаток, \
         КоличествоПриход, КоличествоРасход, КоличествоОборот \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20270101', '20270131') \
         УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![
            vec![
                nom1.clone(),
                Value::Number(2.0),
                Value::Number(4.0),
                Value::Number(2.0),
                Value::Number(0.0),
                Value::Number(2.0),
            ],
            vec![
                nom2.clone(),
                Value::Number(0.0),
                Value::Number(4.0),
                Value::Number(4.0),
                Value::Number(0.0),
                Value::Number(4.0),
            ],
        ]
    );
}

#[test]
fn w26_accumulation_balances_and_turnovers_periodicity() {
    let mut db = demo_db();
    db.post_document("Заказы", "00000002").unwrap();
    let nom1 = ref_nom("000000001");
    let nom2 = ref_nom("000000002");

    // Add an expense movement on 15.01.2027: 1 unit of nom1 written off.
    let mut doc = db.new_document("Заказы").unwrap();
    doc.date = "15.01.2027 12:00:00".into();
    let number = db.save_document("Заказы", doc).unwrap();
    db.registers
        .get_mut("ОстаткиТоваров")
        .unwrap()
        .push(Movement {
            registrar: Ref::new("Заказы", &number),
            dims: RowMap::from([("Номенклатура".into(), nom1.clone())]),
            resources: RowMap::from([("Количество".into(), 1.0)]),
            record_kind: 1.0,
        });

    // Monthly buckets. Each bucket row has its own opening balance, turnover
    // and closing balance. A bucket without movements (nom2 in December) is
    // not emitted (default addition method "Движения").
    let monthly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоНачальныйОстаток, \
         КоличествоКонечныйОстаток, КоличествоПриход, КоличествоРасход, КоличествоОборот \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20261201', '20270131', Месяц) \
         УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        monthly.columns,
        vec![
            "Период",
            "Номенклатура",
            "КоличествоНачальныйОстаток",
            "КоличествоКонечныйОстаток",
            "КоличествоПриход",
            "КоличествоРасход",
            "КоличествоОборот",
        ]
    );
    assert_eq!(
        monthly.rows,
        vec![
            vec![
                Value::Date("01.12.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(0.0),
                Value::Number(2.0),
                Value::Number(2.0),
                Value::Number(0.0),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(2.0),
                Value::Number(1.0),
                Value::Number(1.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(0.0),
                Value::Number(4.0),
                Value::Number(4.0),
                Value::Number(0.0),
                Value::Number(4.0),
            ],
        ]
    );

    // A range starting in January keeps December movement in the opening
    // balance only; no December row is emitted.
    let january_only = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоНачальныйОстаток, \
         КоличествоКонечныйОстаток, КоличествоОборот \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20270101', '20270131', Месяц) \
         УПОРЯДОЧИТЬ ПО Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        january_only.rows,
        vec![
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(1.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(0.0),
                Value::Number(4.0),
                Value::Number(4.0),
            ],
        ]
    );

    // Quarter buckets: December is Q4 2026, January is Q1 2027.
    let quarterly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоКонечныйОстаток \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20261201', '20270131', Квартал) \
         УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        quarterly.rows,
        vec![
            vec![
                Value::Date("01.10.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(3.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(4.0),
            ],
        ]
    );

    // Year buckets: 2026 (doc1) and 2027 (doc2 + expense) are separate rows;
    // the 2027 opening balance carries the 2026 closing balance.
    let yearly = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоНачальныйОстаток, \
         КоличествоКонечныйОстаток, КоличествоПриход, КоличествоРасход, КоличествоОборот \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20260101', '20271231', Год) \
         УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        yearly.rows,
        vec![
            vec![
                Value::Date("01.01.2026 00:00:00".into()),
                nom1.clone(),
                Value::Number(0.0),
                Value::Number(2.0),
                Value::Number(2.0),
                Value::Number(0.0),
                Value::Number(2.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom1.clone(),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(2.0),
                Value::Number(1.0),
                Value::Number(1.0),
            ],
            vec![
                Value::Date("01.01.2027 00:00:00".into()),
                nom2.clone(),
                Value::Number(0.0),
                Value::Number(4.0),
                Value::Number(4.0),
                Value::Number(0.0),
                Value::Number(4.0),
            ],
        ]
    );

    // Fifth argument is the condition filter; fourth is the modeled addition
    // method no-op.
    let filtered = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоКонечныйОстаток \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20261201', '20270131', Месяц, , Номенклатура = &Н) \
         УПОРЯДОЧИТЬ ПО Период",
        &params(&[("Н", nom2.clone())]),
    )
    .unwrap();
    assert_eq!(
        filtered.rows,
        vec![vec![
            Value::Date("01.01.2027 00:00:00".into()),
            nom2.clone(),
            Value::Number(4.0),
        ]]
    );

    // Periodicity from a query parameter and English names.
    let by_param = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоКонечныйОстаток \
         ИЗ ОстаткиТоваров.ОстаткиИОбороты('20261201', '20270131', &Период) \
         УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[("Период", Value::String("Месяц".into()))]),
    )
    .unwrap();
    assert_eq!(by_param.rows.len(), 3);
    let english = execute(
        &db,
        "ВЫБРАТЬ Период, Номенклатура, КоличествоКонечныйОстаток \
         ИЗ ОстаткиТоваров.BalancesAndTurnovers('20261201', '20270131', Month) \
         УПОРЯДОЧИТЬ ПО Номенклатура, Период",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(english.rows, by_param.rows);

    // `Авто` remains a modeled no-op (no period column, same as omitted).
    let auto = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.ОстаткиИОбороты('20270101', '20270131', Авто)",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(auto.columns.iter().filter(|c| c.as_str() == "Период").count(), 0);
    assert_eq!(auto.rows.len(), 2);
    // Explicit `Регистратор` periodicity is an explicit limitation.
    let by_registrar = execute(
        &db,
        "ВЫБРАТЬ * ИЗ ОстаткиТоваров.ОстаткиИОбороты('20270101', '20270131', Регистратор)",
        &params(&[]),
    );
    assert!(matches!(by_registrar, Err(QueryError::Unsupported(_))));
}

// ---------------------------------------------------------------------------
// Accounting register virtual tables (balances, turnovers, Dt/Ct, movements).
// ---------------------------------------------------------------------------

#[test]
fn w26_accounting_balances_turnovers_and_dtct() {
    let db = accounting_db();
    let acc41 = ref_acc(0x41);
    let acc60 = ref_acc(0x60);
    let sub_a = Value::Ref(Ref::new("Chrc1", &"a1".repeat(16)));
    let sub_b = Value::Ref(Ref::new("Chrc1", &"b1".repeat(16)));

    // Остатки on 31.01.2026: only the 10.01 posting (Dt 41 / Ct 60, 100).
    let bal = execute(
        &db,
        "ВЫБРАТЬ Счет, Субконто1, СуммаОстаток, СуммаОстатокДт, СуммаОстатокКт \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки('20260131') \
         УПОРЯДОЧИТЬ ПО Счет",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal.rows,
        vec![
            vec![
                acc41.clone(),
                sub_a.clone(),
                Value::Number(100.0),
                Value::Number(100.0),
                Value::Number(0.0),
            ],
            vec![
                acc60.clone(),
                sub_b.clone(),
                Value::Number(-100.0),
                Value::Number(0.0),
                Value::Number(100.0),
            ],
        ]
    );

    // Active/passive split follows the chart-of-accounts Kind (60 is
    // активно-пассивный: negative net stays on the credit side).
    let bal60 = execute(
        &db,
        "ВЫБРАТЬ СуммаОстаток, СуммаОстатокДт, СуммаОстатокКт \
         ИЗ РегистрБухгалтерии.БухУчет.Остатки('20260131') ГДЕ Счет = &С",
        &params(&[("С", acc60.clone())]),
    )
    .unwrap();
    assert_eq!(
        bal60.rows,
        vec![vec![
            Value::Number(-100.0),
            Value::Number(0.0),
            Value::Number(100.0),
        ]]
    );

    // Обороты('20260101','20260228'): four accounts participate in the
    // postings (41/51/60/90); each row has net turnover = Дт - Кт.
    let turn = execute(
        &db,
        "ВЫБРАТЬ Счет, СуммаОборот, СуммаОборотДт, СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.Обороты('20260101', '20260228') \
         УПОРЯДОЧИТЬ ПО Счет",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        turn.rows,
        vec![
            vec![
                acc41.clone(),
                Value::Number(150.0),
                Value::Number(150.0),
                Value::Number(0.0),
            ],
            vec![
                ref_acc(0x51),
                Value::Number(-30.0),
                Value::Number(0.0),
                Value::Number(30.0),
            ],
            vec![
                acc60.clone(),
                Value::Number(-70.0),
                Value::Number(30.0),
                Value::Number(100.0),
            ],
            vec![
                ref_acc(0x90),
                Value::Number(-50.0),
                Value::Number(0.0),
                Value::Number(50.0),
            ],
        ]
    );

    // ОстаткиИОбороты with Авто no-op: start/end balances and turnovers.
    let both = execute(
        &db,
        "ВЫБРАТЬ Счет, СуммаНачальныйОстаток, СуммаКонечныйОстаток, \
         СуммаОборот, СуммаОборотДт, СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ОстаткиИОбороты('20260101', '20260228', Авто, , ) \
         УПОРЯДОЧИТЬ ПО Счет",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        both.rows,
        vec![
            vec![
                acc41.clone(),
                Value::Number(0.0),
                Value::Number(150.0),
                Value::Number(150.0),
                Value::Number(150.0),
                Value::Number(0.0),
            ],
            vec![
                ref_acc(0x51),
                Value::Number(0.0),
                Value::Number(-30.0),
                Value::Number(-30.0),
                Value::Number(0.0),
                Value::Number(30.0),
            ],
            vec![
                acc60.clone(),
                Value::Number(0.0),
                Value::Number(-70.0),
                Value::Number(-70.0),
                Value::Number(30.0),
                Value::Number(100.0),
            ],
            vec![
                ref_acc(0x90),
                Value::Number(0.0),
                Value::Number(-50.0),
                Value::Number(-50.0),
                Value::Number(0.0),
                Value::Number(50.0),
            ],
        ]
    );

    // ОборотыДтКт('20260101','20260131'): one correspondence row with the
    // debit/credit subconto decoded from Value+Kind pairs.
    let dtct = execute(
        &db,
        "ВЫБРАТЬ СчетДт, СчетКт, СубконтоДт1, СубконтоКт1, СуммаОборотДт, СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ОборотыДтКт('20260101', '20260131')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        dtct.rows,
        vec![vec![
            acc41.clone(),
            acc60.clone(),
            sub_a.clone(),
            sub_b.clone(),
            Value::Number(100.0),
            Value::Number(100.0),
        ]]
    );

    // ДвиженияССубконто: per-account/subconto turnovers in the same range.
    let movements = execute(
        &db,
        "ВЫБРАТЬ Счет, Субконто1, СуммаОборотДт, СуммаОборотКт \
         ИЗ РегистрБухгалтерии.БухУчет.ДвиженияССубконто('20260101', '20260131') \
         УПОРЯДОЧИТЬ ПО Счет",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        movements.rows,
        vec![
            vec![
                acc41.clone(),
                sub_a.clone(),
                Value::Number(100.0),
                Value::Number(0.0),
            ],
            vec![
                acc60.clone(),
                sub_b.clone(),
                Value::Number(0.0),
                Value::Number(100.0),
            ],
        ]
    );

    // Explicit non-auto periodicity is still an explicit modeled limitation.
    let monthly = execute(
        &db,
        "ВЫБРАТЬ * ИЗ РегистрБухгалтерии.БухУчет.Обороты('20260101', '20260228', Месяц)",
        &params(&[]),
    );
    assert!(matches!(monthly, Err(QueryError::Unsupported(_))));
}

#[test]
fn w26_calculation_register_virtual_tables() {
    let db = calculation_db();
    let org = Value::Ref(Ref::new("Reference1", &"11".repeat(16)));
    let emp1 = Value::Ref(Ref::new("Reference2", &"21".repeat(16)));
    let emp2 = Value::Ref(Ref::new("Reference2", &"22".repeat(16)));

    let bal = execute(
        &db,
        "ВЫБРАТЬ Организация, Сотрудник, РезультатОстаток \
         ИЗ РегистрРасчета.Расчет.Остатки('20260131')",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        bal.rows,
        vec![vec![org.clone(), emp1.clone(), Value::Number(1000.0)]]
    );

    // Storno row (10.02) negates the resource; inactive row is ignored.
    let turn = execute(
        &db,
        "ВЫБРАТЬ Сотрудник, РезультатОборот КАК Оборот \
         ИЗ РегистрРасчета.Расчет.Обороты('20260201', '20260228') \
         УПОРЯДОЧИТЬ ПО Сотрудник",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        turn.rows,
        vec![
            vec![emp1.clone(), Value::Number(500.0)],
            vec![emp2.clone(), Value::Number(-100.0)],
        ]
    );
}

// ---------------------------------------------------------------------------
// JOINs: INNER / LEFT / RIGHT / FULL and NULL keys.
// ---------------------------------------------------------------------------

#[test]
fn w26_join_battery_with_null_keys() {
    let db = demo_db();
    let left = "(ВЫБРАТЬ 1 КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 2 КАК X \
                ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ NULL КАК X)";
    let right = "(ВЫБРАТЬ 1 КАК X, 10 КАК Y ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 3 КАК X, 30 КАК Y \
                 ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ NULL КАК X, 40 КАК Y)";

    // INNER: only definite equal non-NULL keys match (1,10).
    let inner = execute(
        &db,
        &format!(
            "ВЫБРАТЬ А.X КАК AX, Б.X КАК BX, Б.Y КАК Y \
             ИЗ {} КАК А ВНУТРЕННЕЕ СОЕДИНЕНИЕ {} КАК Б ПО А.X = Б.X \
             УПОРЯДОЧИТЬ ПО AX",
            left, right
        ),
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        inner.rows,
        vec![vec![
            Value::Number(1.0),
            Value::Number(1.0),
            Value::Number(10.0),
        ]]
    );

    // LEFT: unmatched left rows get NULL right fields; NULL keys never match.
    let left_join = execute(
        &db,
        &format!(
            "ВЫБРАТЬ А.X КАК AX, Б.X КАК BX, Б.Y КАК Y \
             ИЗ {} КАК А ЛЕВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ {} КАК Б ПО А.X = Б.X \
             УПОРЯДОЧИТЬ ПО AX, Y",
            left, right
        ),
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        left_join.rows,
        vec![
            vec![Value::Null, Value::Null, Value::Null],
            vec![
                Value::Number(1.0),
                Value::Number(1.0),
                Value::Number(10.0),
            ],
            vec![Value::Number(2.0), Value::Null, Value::Null],
        ]
    );

    // RIGHT: unmatched right rows (3/30 and NULL/40) get NULL left fields.
    let right_join = execute(
        &db,
        &format!(
            "ВЫБРАТЬ А.X КАК AX, Б.X КАК BX, Б.Y КАК Y \
             ИЗ {} КАК А ПРАВОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ {} КАК Б ПО А.X = Б.X \
             УПОРЯДОЧИТЬ ПО Y",
            left, right
        ),
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        right_join.rows,
        vec![
            vec![
                Value::Number(1.0),
                Value::Number(1.0),
                Value::Number(10.0),
            ],
            vec![Value::Null, Value::Number(3.0), Value::Number(30.0)],
            vec![Value::Null, Value::Null, Value::Number(40.0)],
        ]
    );

    // FULL: matched pair + unmatched rows from both sides.
    let full_join = execute(
        &db,
        &format!(
            "ВЫБРАТЬ А.X КАК AX, Б.X КАК BX, Б.Y КАК Y \
             ИЗ {} КАК А ПОЛНОЕ ВНЕШНЕЕ СОЕДИНЕНИЕ {} КАК Б ПО А.X = Б.X \
             УПОРЯДОЧИТЬ ПО AX, Y",
            left, right
        ),
        &params(&[]),
    )
    .unwrap();
    assert_eq!(full_join.rows.len(), 5);
    assert!(full_join.rows.contains(&vec![
        Value::Number(1.0),
        Value::Number(1.0),
        Value::Number(10.0),
    ]));
    assert!(full_join.rows.contains(&vec![Value::Number(2.0), Value::Null, Value::Null]));
    assert!(full_join.rows.contains(&vec![Value::Null, Value::Number(3.0), Value::Number(30.0)]));
    assert!(full_join.rows.contains(&vec![Value::Null, Value::Null, Value::Null]));
    assert!(full_join.rows.contains(&vec![Value::Null, Value::Null, Value::Number(40.0)]));

    // JOIN ... ON NULL = NULL never matches; IS NULL filter finds unmatched.
    let filtered = execute(
        &db,
        "ВЫБРАТЬ Н.Код, Т.Номенклатура ЕСТЬ NULL КАК Нет \
         ИЗ Номенклатура КАК Н ЛЕВОЕ СОЕДИНЕНИЕ Заказы.Товары КАК Т \
           ПО Н.Ссылка = Т.Номенклатура И Т.Цена > 500 \
         УПОРЯДОЧИТЬ ПО Н.Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        filtered.rows,
        vec![
            vec![Value::String("000000001".into()), Value::Bool(true)],
            vec![Value::String("000000002".into()), Value::Bool(true)],
        ]
    );
}

// ---------------------------------------------------------------------------
// ИТОГИ totals.
// ---------------------------------------------------------------------------

#[test]
fn w26_totals_overall_groups_details_and_aggregates() {
    let db = demo_db();
    let res = execute(
        &db,
        "ВЫБРАТЬ Цена, Код ИЗ Номенклатура \
         ИТОГИ КОЛИЧЕСТВО(Код), СУММА(Цена) ПО ОБЩИЕ, Цена \
         УПОРЯДОЧИТЬ ПО Цена",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        res.rows,
        vec![
            // overall: SUM(Цена)=350, COUNT(Код)=2
            vec![Value::Number(350.0), Value::Number(2.0)],
            // group Цена=100
            vec![Value::Number(100.0), Value::Number(1.0)],
            vec![Value::Number(100.0), Value::String("000000001".into())],
            // group Цена=250
            vec![Value::Number(250.0), Value::Number(1.0)],
            vec![Value::Number(250.0), Value::String("000000002".into())],
        ]
    );

    // Documents totals: overall COUNT=2, grouped by Проведен (true/false).
    let docs = execute(
        &db,
        "ВЫБРАТЬ Проведен, Номер ИЗ Заказы \
         ИТОГИ КОЛИЧЕСТВО(Номер) ПО ОБЩИЕ, Проведен",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        docs.rows,
        vec![
            vec![Value::Null, Value::Number(2.0)],
            vec![Value::Bool(true), Value::Number(1.0)],
            vec![Value::Bool(true), Value::String("00000001".into())],
            vec![Value::Bool(false), Value::Number(1.0)],
            vec![Value::Bool(false), Value::String("00000002".into())],
        ]
    );

    // Multiple group fields emit nested subtotals before their details:
    // Товары has price 100 (doc1 + doc2) and price 250 (doc2).
    let nested = execute(
        &db,
        "ВЫБРАТЬ Т.Цена, Т.Номер ИЗ Заказы.Товары КАК Т \
         ИТОГИ КОЛИЧЕСТВО(Т.Номер) ПО Т.Цена, Т.Номер \
         УПОРЯДОЧИТЬ ПО Т.Цена, Т.Номер",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        nested.rows,
        vec![
            // Цена=100 subtotal
            vec![Value::Number(100.0), Value::Number(2.0)],
            // Цена=100 / Номер=00000001 subtotal + detail
            vec![Value::Number(100.0), Value::Number(1.0)],
            vec![Value::Number(100.0), Value::String("00000001".into())],
            // Цена=100 / Номер=00000002 subtotal + detail
            vec![Value::Number(100.0), Value::Number(1.0)],
            vec![Value::Number(100.0), Value::String("00000002".into())],
            // Цена=250 subtotal + subgroup/detail
            vec![Value::Number(250.0), Value::Number(1.0)],
            vec![Value::Number(250.0), Value::Number(1.0)],
            vec![Value::Number(250.0), Value::String("00000002".into())],
        ]
    );
}

// ---------------------------------------------------------------------------
// Functions: string, date, conversion/formatting, arithmetic and division.
// ---------------------------------------------------------------------------

#[test]
fn w26_string_date_format_and_division_functions() {
    let db = demo_db();

    let strings = execute(
        &db,
        "ВЫБРАТЬ ВРЕГ(\"abв\") КАК В1, НРЕГ(\"АБc\") КАК Н1, ДЛИНАСТРОКИ(\"привет\") КАК Д1, \
         СОКРЛ(\"  a\") КАК Л1, СОКРП(\"a  \") КАК П1, СОКР(\" a \") КАК С1, \
         ПОДСТРОКА(\"abcdef\", 2, 3) КАК ПС, ПОДСТРОКА(\"abcdef\", 4) КАК ПС2, \
         СТРНАЙТИ(\"abcabc\", \"b\") КАК НАЙТИ, СТРЗАМЕНИТЬ(\"a-b-a\", \"a\", \"x\") КАК ЗАМ, \
         СТРОКА(42) КАК СТР, ЧИСЛО(\"12,5\") КАК ЧИС",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        strings.rows,
        vec![vec![
            Value::String("ABВ".into()),
            Value::String("абc".into()),
            Value::Number(6.0),
            Value::String("a".into()),
            Value::String("a".into()),
            Value::String("a".into()),
            Value::String("bcd".into()),
            Value::String("def".into()),
            Value::Number(2.0),
            Value::String("x-b-x".into()),
            Value::String("42".into()),
            Value::Number(12.5),
        ]]
    );

    // Dates: parts, add-date, period start, chronological comparison.
    let dates = execute(
        &db,
        "ВЫБРАТЬ ГОД('20270131') КАК Г, МЕСЯЦ('20270131') КАК М, ДЕНЬ('20270131') КАК Д, \
         ДЕНЬГОДА('20270131') КАК ДГ, КВАРТАЛ('20270131') КАК КВ, \
         ЧАС('20270131134530') КАК Ч, МИНУТА('20270131134530') КАК МИ, \
         СЕКУНДА('20270131134530') КАК С, \
         ДОБАВИТЬКДАТЕ('20270131', ДЕНЬ, 1) КАК Д1, \
         ДОБАВИТЬКДАТЕ('20270131', МЕСЯЦ, 1) КАК М1, \
         НАЧАЛОПЕРИОДА('20270215', МЕСЯЦ) КАК НП, \
         '20270102' > '20261231' КАК БОЛЬШЕ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        dates.rows,
        vec![vec![
            Value::Number(2027.0),
            Value::Number(1.0),
            Value::Number(31.0),
            Value::Number(31.0),
            Value::Number(1.0),
            Value::Number(13.0),
            Value::Number(45.0),
            Value::Number(30.0),
            Value::Date("01.02.2027 00:00:00".into()),
            Value::Date("28.02.2027 00:00:00".into()),
            Value::Date("01.02.2027 00:00:00".into()),
            Value::Bool(true),
        ]]
    );

    // Rounding, truncation, absolute and scalar min/max.
    let numeric = execute(
        &db,
        "ВЫБРАТЬ ОКР(2.345, 2) КАК О, ЦЕЛ(-2.9) КАК Ц, АБС(-7.5) КАК А, \
         МИН(3, 1, 2) КАК МН, МАКС(3, 1, 2) КАК МК",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        numeric.rows,
        vec![vec![
            Value::Number(2.35),
            Value::Number(-2.0),
            Value::Number(7.5),
            Value::Number(1.0),
            Value::Number(3.0),
        ]]
    );

    // Division yields exact numeric values (not integer truncation); division
    // by zero is a modeled error.
    let div = execute(
        &db,
        "ВЫБРАТЬ 10 / 4 КАК Д1, -7 / 2 КАК Д2, (10 / 4) * 2 КАК Д3",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        div.rows,
        vec![vec![
            Value::Number(2.5),
            Value::Number(-3.5),
            Value::Number(5.0),
        ]]
    );
    let by_zero = execute(&db, "ВЫБРАТЬ 1 / 0 КАК Д", &params(&[]));
    assert!(matches!(by_zero, Err(QueryError::Unsupported(_))));
}

// ---------------------------------------------------------------------------
// NULL / Undefined / 3VL edge cases (COM-verified table from W24-B).
// ---------------------------------------------------------------------------

#[test]
fn w26_null_undefined_three_valued_logic_and_string_functions() {
    let db = demo_db();

    let logic = execute(
        &db,
        "ВЫБРАТЬ NULL = NULL КАК Н1, NULL <> NULL КАК Н2, NULL = Неопределено КАК Н3, \
         Неопределено = Неопределено КАК У1, Неопределено < 1 КАК У2, \
         NULL И ЛОЖЬ КАК И1, NULL И ИСТИНА КАК И2, \
         NULL ИЛИ ИСТИНА КАК ИЛ1, NULL ИЛИ ЛОЖЬ КАК ИЛ2, НЕ NULL КАК НЕ1, \
         ЕСТЬNULL(NULL, 7) КАК Е1, ЕСТЬNULL(Неопределено, 7) КАК Е2, \
         NULL ЕСТЬ NULL КАК ЕС1, Неопределено ЕСТЬ NULL КАК ЕС2",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        logic.rows,
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Null,
            Value::Bool(true),
            Value::Null,
            Value::Null,
            Value::Number(7.0),
            Value::Undefined,
            Value::Bool(true),
            Value::Bool(false),
        ]]
    );

    // IN / BETWEEN / LIKE with NULL (documented COM results: a non-NULL lhs
    // with NULL in the list yields definite false for non-matching values).
    let preds = execute(
        &db,
        "ВЫБРАТЬ NULL В (1, 2) КАК В1, NULL В (NULL) КАК В2, \
         1 В (NULL) КАК В3, 2 В (1, NULL) КАК В4, 1 В (1, NULL) КАК В5, \
         2 НЕ В (1, 3) КАК НВ1, 2 НЕ В (2, 3) КАК НВ2, \
         NULL МЕЖДУ 1 И 2 КАК М1, 3 МЕЖДУ 1 И NULL КАК М2, \
         \"abc\" ПОДОБНО \"%B%\" КАК Л1, \"abc\" ПОДОБНО NULL КАК Л2",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        preds.rows,
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Null,
            Value::Null,
            Value::Bool(true),
            Value::Null,
        ]]
    );

    // Legacy quirk documented in W24-B: `NOT IN` with NULL in the list is
    // modeled as logical negation of `IN` (2 IN (1,NULL)=false -> NOT=true).
    let not_in_null = execute(
        &db,
        "ВЫБРАТЬ 2 НЕ В (1, NULL) КАК Р1, 1 НЕ В (1, NULL) КАК Р2, \
         NULL НЕ В (1, 2) КАК Р3",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        not_in_null.rows,
        vec![vec![
            Value::Bool(true),
            Value::Bool(false),
            Value::Null,
        ]]
    );

    // String/date functions propagate NULL (1C: NULL argument -> NULL).
    let nulls = execute(
        &db,
        "ВЫБРАТЬ ВРЕГ(NULL) КАК В, НРЕГ(NULL) КАК Н, ДЛИНАСТРОКИ(NULL) КАК Д, \
         СОКРЛ(NULL) КАК Л, СОКРП(NULL) КАК П, СОКР(NULL) КАК С, \
         ПОДСТРОКА(NULL, 1, 2) КАК ПС, ПОДСТРОКА(\"abc\", NULL, 1) КАК ПС2, \
         СТРНАЙТИ(NULL, \"a\") КАК НАЙТИ, СТРЗАМЕНИТЬ(\"abc\", NULL, \"x\") КАК ЗАМ, \
         ПРЕДСТАВЛЕНИЕ(NULL) КАК ПР, СТРОКА(NULL) КАК СТР",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(nulls.rows, vec![vec![
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::Null,
        Value::String(String::new()),
    ]]);

    // Empty aggregates are NULL; COUNT counts Undefined as a value but skips
    // SQL NULL; arithmetic with NULL propagates NULL.
    let aggs = execute(
        &db,
        "ВЫБРАТЬ СУММА(Цена) КАК С, МИН(Цена) КАК МН, МАКС(Цена) КАК МК, \
         КОЛИЧЕСТВО(NULL) КАК КН, КОЛИЧЕСТВО(Неопределено) КАК КУ \
         ИЗ Номенклатура ГДЕ Ложь",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        aggs.rows,
        vec![vec![
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Number(0.0),
            Value::Number(0.0),
        ]]
    );
    let counts = execute(
        &db,
        "ВЫБРАТЬ КОЛИЧЕСТВО(NULL) КАК КН, КОЛИЧЕСТВО(Неопределено) КАК КУ \
         ИЗ Номенклатура",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        counts.rows,
        vec![vec![Value::Number(0.0), Value::Number(2.0)]]
    );
    let arith = execute(
        &db,
        "ВЫБРАТЬ NULL + 1 КАК А1, 2 * NULL КАК А2, NULL / 0 КАК А3, -NULL КАК А4",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(arith.rows, vec![vec![Value::Null; 4]]);
}

// ---------------------------------------------------------------------------
// Ordering/grouping, subqueries and temporary tables.
// ---------------------------------------------------------------------------

#[test]
fn w26_ordering_grouping_subqueries_and_temp_tables() {
    let db = demo_db();

    // Ordering: NULL first ascending / last descending, numeric/string/date
    // ordering, aliases and expressions in ORDER BY.
    let ordered = execute(
        &db,
        "ВЫБРАТЬ Т.X КАК X \
         ИЗ (ВЫБРАТЬ 2 КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ NULL КАК X \
              ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X) КАК Т \
         УПОРЯДОЧИТЬ ПО X",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        ordered.rows,
        vec![
            vec![Value::Null],
            vec![Value::Number(1.0)],
            vec![Value::Number(2.0)],
        ]
    );
    let desc = execute(
        &db,
        "ВЫБРАТЬ Т.X КАК X \
         ИЗ (ВЫБРАТЬ 2 КАК X ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ NULL КАК X \
              ОБЪЕДИНИТЬ ВСЕ ВЫБРАТЬ 1 КАК X) КАК Т \
         УПОРЯДОЧИТЬ ПО X УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        desc.rows,
        vec![
            vec![Value::Number(2.0)],
            vec![Value::Number(1.0)],
            vec![Value::Null],
        ]
    );

    let catalog_order = execute(
        &db,
        "ВЫБРАТЬ Код, Цена * 2 КАК Двойная ИЗ Номенклатура \
         УПОРЯДОЧИТЬ ПО Двойная УБЫВ",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        catalog_order.rows,
        vec![
            vec![Value::String("000000002".into()), Value::Number(500.0)],
            vec![Value::String("000000001".into()), Value::Number(200.0)],
        ]
    );

    // Grouping + HAVING + ORDER BY aggregate alias.
    let grouped = execute(
        &db,
        "ВЫБРАТЬ Т.Номенклатура КАК Н, КОЛИЧЕСТВО(*) КАК Строк, СУММА(Т.Количество) КАК Кол \
         ИЗ Заказы.Товары КАК Т \
         СГРУППИРОВАТЬ ПО Т.Номенклатура \
         ИМЕЮЩИЕ КОЛИЧЕСТВО(*) > 0 УПОРЯДОЧИТЬ ПО Строк УБЫВ, Н",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        grouped.rows,
        vec![
            vec![
                ref_nom("000000001"),
                Value::Number(2.0),
                Value::Number(4.0),
            ],
            vec![
                ref_nom("000000002"),
                Value::Number(1.0),
                Value::Number(4.0),
            ],
        ]
    );

    // Scalar subquery in WHERE/IN, derived table subquery, and temp tables.
    let sub = execute(
        &db,
        "ВЫБРАТЬ Код ИЗ Номенклатура \
         ГДЕ Ссылка В (ВЫБРАТЬ Номенклатура ИЗ Заказы.Товары \
                      ГДЕ Количество = 4) \
         УПОРЯДОЧИТЬ ПО Код",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        sub.rows,
        vec![vec![Value::String("000000002".into())]]
    );

    let pkg = execute(
        &db,
        "ВЫБРАТЬ Номенклатура КАК Н, СУММА(Количество) КАК Кол \
         ПОМЕСТИТЬ ВТ ИЗ Заказы.Товары СГРУППИРОВАТЬ ПО Номенклатура;
         ВЫБРАТЬ ВТ.Н, ВТ.Кол ИЗ ВТ КАК ВТ ГДЕ ВТ.Кол >= 2 УПОРЯДОЧИТЬ ПО ВТ.Кол УБЫВ, ВТ.Н",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        pkg.rows,
        vec![
            vec![ref_nom("000000001"), Value::Number(4.0)],
            vec![ref_nom("000000002"), Value::Number(4.0)],
        ]
    );

    // Information-register slices (periodic) for completeness of virtual
    // table coverage.
    let mut rates = db_with_currency_register(true);
    add_rate(&mut rates, Some("01.01.2027 00:00:00"), "USD", 70.0, 1.0);
    add_rate(&mut rates, Some("10.01.2027 00:00:00"), "USD", 72.0, 1.0);
    add_rate(&mut rates, Some("05.01.2027 00:00:00"), "EUR", 80.0, 10.0);
    let slice = execute(
        &rates,
        "ВЫБРАТЬ Валюта, Курс ИЗ КурсыВалют.СрезПоследних('20270107') УПОРЯДОЧИТЬ ПО Валюта",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        slice.rows,
        vec![
            vec![Value::String("EUR".into()), Value::Number(80.0)],
            vec![Value::String("USD".into()), Value::Number(70.0)],
        ]
    );

    // Raw-table fallback still works alongside typed sources (smoke).
    let raw = raw_db();
    let raw_res = execute(
        &raw,
        "ВЫБРАТЬ Code, Amount ИЗ raw.Reference53 УПОРЯДОЧИТЬ ПО Code",
        &params(&[]),
    )
    .unwrap();
    assert_eq!(
        raw_res.rows,
        vec![
            vec![Value::String("001".into()), Value::Number(10.5)],
            vec![Value::String("002".into()), Value::Number(20.0)],
        ]
    );
}
