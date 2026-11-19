//! Sonda da task T5 (medir o retrabalho): lê o `feedback.jsonl` **já gravado** e
//! estabelece a linha de base, com os instantes normalizados para milissegundos.
//!
//! Nada de instrumentação nova: o relato de atrito já traz causa (`kind`), modo
//! (`mode`) e operação (`tool`), e é só isso que o arquivo sabe dizer. O
//! `ts_ms` vem em duas casas históricas — `memory::now()` gravava segundos (10
//! dígitos) e `memory::now_ms()` grava milissegundos (13 dígitos) — então a
//! leitura normaliza as duas e **sinaliza** o que não cabe em nenhuma delas em
//! vez de adivinhar ou descartar.
//!
//! Rodar:
//!
//! ```text
//! cargo test -p tupi-app --test rework_baseline -- --nocapture
//! TUPI_FEEDBACK_PATH=/caminho/feedback.jsonl \
//!   cargo test -p tupi-app --test rework_baseline -- --nocapture
//! ```
//!
//! O relatório também é gravado em `target/rework-baseline.txt`.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Todo valor abaixo disto é leitura em segundos, não em milissegundos: 10^11
/// ms ainda é 1973 e 10^11 s é o ano 5138, então o meio não é ambíguo.
const SECONDS_CEILING: u64 = 100_000_000_000;

/// Acima disto não é segundo nem milissegundo: 10^14 ms é o ano 5138. O que
/// sobra é microssegundo ou lixo, e vira desvio.
const MILLIS_CEILING: u64 = SECONDS_CEILING * 1000;

const UNKNOWN: &str = "(desconhecido)";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|path| path.parent())
        .map(|path| path.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Qual casa o `ts_ms` bruto estava usando. `Missing` e `Implausible` são
/// desvios: o instante é desconhecido, não 1970 e não o valor cru.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// 13 dígitos: o formato corrente.
    Milliseconds,
    /// 10 dígitos: registro legado gravado em segundos.
    Seconds,
    /// Campo ausente ou zero.
    Missing,
    /// Fora das duas casas plausíveis: fica como veio e é sinalizado.
    Implausible,
}

impl Unit {
    fn label(self) -> &'static str {
        match self {
            Unit::Milliseconds => "ms",
            Unit::Seconds => "s->ms",
            Unit::Missing => "ausente",
            Unit::Implausible => "invalida",
        }
    }

    fn known(self) -> bool {
        matches!(self, Unit::Milliseconds | Unit::Seconds)
    }
}

/// Normaliza o instante para milissegundos e diz de onde ele veio.
fn normalize_ts(raw: u64) -> (u64, Unit) {
    if raw == 0 {
        (0, Unit::Missing)
    } else if raw < SECONDS_CEILING {
        (raw.saturating_mul(1000), Unit::Seconds)
    } else if raw < MILLIS_CEILING {
        (raw, Unit::Milliseconds)
    } else {
        (raw, Unit::Implausible)
    }
}

/// Primeiro campo textual, aparado; vazio vira `(desconhecido)` em vez de
/// sumir da tabela.
fn field(value: &serde_json::Value, name: &str) -> String {
    value[name]
        .as_str()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| UNKNOWN.to_string())
}

/// `ts_ms` aceita número e string porque o arquivo é log de campo, não
/// contrato fechado.
fn raw_stamp(value: &serde_json::Value) -> u64 {
    match &value["ts_ms"] {
        serde_json::Value::Number(number) => number.as_u64().unwrap_or(0),
        serde_json::Value::String(text) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

#[derive(Default, Clone, Copy)]
struct Units {
    millis: u64,
    seconds: u64,
    missing: u64,
    implausible: u64,
}

impl Units {
    fn bump(&mut self, unit: Unit) {
        match unit {
            Unit::Milliseconds => self.millis += 1,
            Unit::Seconds => self.seconds += 1,
            Unit::Missing => self.missing += 1,
            Unit::Implausible => self.implausible += 1,
        }
    }

    fn deviations(&self) -> u64 {
        self.missing + self.implausible
    }
}

#[derive(Default, Clone)]
struct Row {
    records: u64,
    units: Units,
    first: Option<u64>,
    last: Option<u64>,
}

#[derive(Default)]
struct Baseline {
    lines: u64,
    readable: u64,
    malformed: u64,
    units: Units,
    first: Option<u64>,
    last: Option<u64>,
    /// (causa, modo, operação) -> linha. A chave é o que o arquivo sabe
    /// distinguir; o que falta vira `(desconhecido)`, nunca é omitido.
    rows: BTreeMap<(String, String, String), Row>,
}

fn aggregate<'a, I>(lines: I) -> Baseline
where
    I: IntoIterator<Item = &'a str>,
{
    let mut baseline = Baseline::default();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        baseline.lines += 1;
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            baseline.malformed += 1;
            continue;
        };
        baseline.readable += 1;
        let (ts_ms, unit) = normalize_ts(raw_stamp(&value));
        baseline.units.bump(unit);
        let key = (
            field(&value, "kind"),
            field(&value, "mode"),
            field(&value, "tool"),
        );
        let row = baseline.rows.entry(key).or_default();
        row.records += 1;
        row.units.bump(unit);
        if unit.known() {
            row.first = Some(row.first.map_or(ts_ms, |first| first.min(ts_ms)));
            row.last = Some(row.last.map_or(ts_ms, |last| last.max(ts_ms)));
            baseline.first = Some(baseline.first.map_or(ts_ms, |first| first.min(ts_ms)));
            baseline.last = Some(baseline.last.map_or(ts_ms, |last| last.max(ts_ms)));
        }
    }
    baseline
}

/// Data civil invertida (Hinnant), para o relatório não sair em epoch.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn utc_stamp(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let rest = ms % 86_400_000;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600_000,
        (rest / 60_000) % 60,
        (rest / 1000) % 60
    )
}

fn stamp_of(instant: Option<u64>) -> String {
    instant.map(utc_stamp).unwrap_or_else(|| "sem instante".to_string())
}

fn render(baseline: &Baseline, path: &std::path::Path) -> String {
    let mut report = String::new();
    report.push_str("# retrabalho (feedback.jsonl) — linha de base\n\n");
    report.push_str(&format!("arquivo: {}\n", path.display()));
    report.push_str(&format!(
        "linhas: {} · legíveis: {} · ilegíveis: {}\n",
        baseline.lines, baseline.readable, baseline.malformed
    ));
    report.push_str(&format!(
        "instantes: ms {} · {} {} · {} {} · {} {}\n",
        baseline.units.millis,
        Unit::Seconds.label(),
        baseline.units.seconds,
        Unit::Missing.label(),
        baseline.units.missing,
        Unit::Implausible.label(),
        baseline.units.implausible,
    ));
    report.push_str(&format!(
        "janela: {} .. {}\n\n",
        stamp_of(baseline.first),
        stamp_of(baseline.last)
    ));

    let mut sorted: Vec<(&(String, String, String), &Row)> = baseline.rows.iter().collect();
    sorted.sort_by(|a, b| b.1.records.cmp(&a.1.records).then(a.0.cmp(b.0)));
    report.push_str("| causa | modo | operação | registros | primeiro | último | unidades |\n");
    report.push_str("| --- | --- | --- | --- | --- | --- | --- |\n");
    for ((cause, mode, tool), row) in &sorted {
        report.push_str(&format!(
            "| {cause} | {mode} | {tool} | {} | {} | {} | ms {} · s->ms {} · ausente {} · invalida {} |\n",
            row.records,
            stamp_of(row.first),
            stamp_of(row.last),
            row.units.millis,
            row.units.seconds,
            row.units.missing,
            row.units.implausible,
        ));
    }

    report.push_str("\n## desvios de unidade\n\n");
    if baseline.units.deviations() == 0 {
        report.push_str("nenhum: todo registro legível trouxe um instante em ms ou em s.\n");
    } else {
        report.push_str(&format!(
            "{} registro(s) sem instante utilizável ({} ausente(s), {} inválido(s)); \
             mantidos na contagem por causa/modo/operação e fora da janela.\n",
            baseline.units.deviations(),
            baseline.units.missing,
            baseline.units.implausible,
        ));
    }

    report.push_str("\n## limites desta medição\n\n");
    report.push_str(
        "- retries: o arquivo tem uma linha por relato, sem par de chamada; repetir a \
         mesma operação depois de uma recusa não é contável aqui — vem da telemetria \
         (`tool_started`/`tool_finished` pareados por `run`+`call`).\n",
    );
    report.push_str(
        "- recusas tardias: recusa que chega depois de o trabalho já ter sido feito \
         (hash velho, símbolo ambíguo) não é distinguível do relato da primeira \
         tentativa sem o desfecho da chamada.\n",
    );
    report.push_str(
        "- retomadas: abrir sessão nova, continuar a mesma sessão e retomar uma spec \
         com `/sdd` aparecem iguais; `session`/`mode` não dizem se houve retomada, \
         então retomada não entra na linha de base.\n",
    );
    report.push_str(
        "- cobertura: relato é opcional, então a contagem é piso, não total de atrito.\n",
    );
    report
}

#[test]
fn rework_baseline() {
    let root = repo_root();
    let path = std::env::var_os("TUPI_FEEDBACK_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".agents/tupi/debug/feedback.jsonl"));
    let Ok(body) = std::fs::read_to_string(&path) else {
        eprintln!("sem {path:?}: sonda ignorada");
        return;
    };

    let baseline = aggregate(body.lines());
    let report = render(&baseline, &path);
    eprintln!("{report}");
    let _ = std::fs::create_dir_all(root.join("target"));
    let _ = std::fs::write(root.join("target/rework-baseline.txt"), &report);
}

#[test]
fn ten_and_thirteen_digit_stamps_land_on_the_same_instant() {
    // o mesmo instante nas duas casas históricas: 1_700_000_000 s e 1_700_000_000_000 ms
    let (legacy_ms, legacy_unit) = normalize_ts(1_700_000_000);
    let (current_ms, current_unit) = normalize_ts(1_700_000_000_000);

    assert_eq!(legacy_unit, Unit::Seconds);
    assert_eq!(current_unit, Unit::Milliseconds);
    assert_eq!(legacy_ms, current_ms);
    assert_eq!(utc_stamp(legacy_ms), "2023-11-14T22:13:20Z");
    assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
}

#[test]
fn an_unusable_stamp_is_flagged_instead_of_dropped() {
    assert_eq!(normalize_ts(0), (0, Unit::Missing));
    assert_eq!(normalize_ts(1_700_000_000_000_000), (1_700_000_000_000_000, Unit::Implausible));

    let lines = [
        r#"{"ts_ms":1700000000,"kind":"schema","mode":"execution","tool":"lookup"}"#,
        r#"{"ts_ms":1700000000000,"kind":"schema","mode":"execution","tool":"lookup"}"#,
        r#"{"kind":"patch","mode":"sdd","tool":"patch"}"#,
        r#"{"ts_ms":1700000000000000,"kind":"hash","mode":"sdd","tool":"edit"}"#,
        "nao e json",
    ];
    let baseline = aggregate(lines.iter().copied());

    assert_eq!(baseline.lines, 5);
    assert_eq!(baseline.readable, 4);
    assert_eq!(baseline.malformed, 1);
    assert_eq!(baseline.units.seconds, 1);
    assert_eq!(baseline.units.millis, 1);
    assert_eq!(baseline.units.missing, 1);
    assert_eq!(baseline.units.implausible, 1);
    // janela só com instantes conhecidos, e os dois conhecidos coincidem
    assert_eq!(baseline.first, Some(1_700_000_000_000));
    assert_eq!(baseline.last, Some(1_700_000_000_000));

    let report = render(&baseline, std::path::Path::new("feedback.jsonl"));
    assert!(report.contains("invalida 1"), "{report}");
    assert!(report.contains("2 registro(s) sem instante utilizável"), "{report}");
}

#[test]
fn the_report_separates_cause_mode_and_operation() {
    let lines = [
        r#"{"ts_ms":1700000000000,"kind":"schema","mode":"execution","tool":"lookup"}"#,
        r#"{"ts_ms":1700000001000,"kind":"schema","mode":"execution","tool":"lookup"}"#,
        r#"{"ts_ms":1700000002000,"kind":"schema","mode":"sdd","tool":"lookup"}"#,
        r#"{"ts_ms":1700000003000,"kind":"hash","mode":"sdd","tool":"edit"}"#,
        r#"{"ts_ms":1700000004000,"kind":"hash","mode":"","tool":null}"#,
    ];
    let baseline = aggregate(lines.iter().copied());
    assert_eq!(baseline.rows.len(), 4);

    let report = render(&baseline, std::path::Path::new("feedback.jsonl"));
    assert!(report.contains("| schema | execution | lookup | 2 |"), "{report}");
    assert!(report.contains("| schema | sdd | lookup | 1 |"), "{report}");
    assert!(report.contains("| hash | sdd | edit | 1 |"), "{report}");
    // campo vazio ou nulo vira `(desconhecido)`, não some da linha
    let unknown_row = format!("| hash | {UNKNOWN} | {UNKNOWN} | 1 |");
    assert!(report.contains(&unknown_row), "{report}");
}

#[test]
fn the_baseline_declares_what_it_cannot_measure() {
    let baseline = aggregate([r#"{"ts_ms":1700000000000,"kind":"x","mode":"m","tool":"t"}"#]);
    let report = render(&baseline, std::path::Path::new("feedback.jsonl"));
    for limite in ["- retries:", "- recusas tardias:", "- retomadas:", "- cobertura:"] {
        assert!(report.contains(limite), "faltou {limite}: {report}");
    }
}
