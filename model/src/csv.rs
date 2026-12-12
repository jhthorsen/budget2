use crate::{ImportRule, Pool, User};
use chrono::NaiveDate;
use csv::{ReaderBuilder, StringRecord};
use encoding_rs::SHIFT_JIS;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs, io::Cursor, path::Path};

const ACCOUNT_HEADING: &str = "FROM_HEADING_ROW";

#[derive(Debug, Deserialize)]
pub struct ColumnMapping {
    #[serde(default)]
    pub csrf_token: String,
    pub file_id: String,
    pub date_column: String,
    pub date_format: Option<String>,
    pub billing_column: Option<String>,
    pub income_column: String,
    pub expense_column: String,
    pub description_column: String,
    pub account_column: Option<String>,
    pub account_fixed_name: Option<String>,
    pub category_column: Option<String>,
    pub currency_multiplier: Option<String>,
    #[serde(skip)]
    header_map: HashMap<String, usize>,
}

impl ColumnMapping {
    fn with_header_map(self, header_map: HashMap<String, usize>) -> Self {
        Self { header_map, ..self }
    }

    fn value<'a>(&self, record: &'a StringRecord, column: &str) -> Result<&'a str, String> {
        let column = column.trim();
        if column.is_empty() {
            return Err("No CSV column selected".to_string());
        }
        self.header_map
            .get(column)
            .and_then(|index| record.get(*index))
            .ok_or_else(|| format!("Column {column} not found"))
    }

    fn optional_value<'a>(
        &self,
        record: &'a StringRecord,
        column: Option<&str>,
    ) -> Option<&'a str> {
        column
            .filter(|column| !column.trim().is_empty())
            .and_then(|column| self.value(record, column).ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

#[derive(Debug, Serialize)]
pub struct ImportError {
    pub row_number: usize,
    pub row_data: String,
    pub error: String,
}

#[derive(Debug, Serialize)]
pub struct ImportResult {
    pub total_rows: usize,
    pub successful: usize,
    /// Already imported rows that got a new billing date.
    pub updated: usize,
    pub skipped: usize,
    pub errors: Vec<ImportError>,
}

#[derive(Debug, Clone)]
pub struct DateFormatOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Default)]
pub struct ColumnSuggestions {
    pub date_column: String,
    pub billing_column: String,
    pub description_column: String,
    pub income_column: String,
    pub expense_column: String,
    pub account_column: String,
    pub category_column: String,
    pub date_formats: Vec<DateFormatOption>,
}

pub fn read_csv_headers(path: &Path) -> Result<Vec<String>, String> {
    let delimiter = detect_delimiter(path)?;
    let mut reader = csv_reader(path, delimiter)?;
    reader
        .headers()
        .map(|headers| headers.iter().map(str::to_owned).collect())
        .map_err(|err| err.to_string())
}

pub fn suggest_columns(path: &Path) -> Result<ColumnSuggestions, String> {
    let delimiter = detect_delimiter(path)?;
    let mut reader = csv_reader(path, delimiter)?;
    let headers: Vec<String> = reader
        .headers()
        .map_err(|err| err.to_string())?
        .iter()
        .map(str::to_owned)
        .collect();
    let samples: Vec<StringRecord> = reader.records().take(25).filter_map(Result::ok).collect();

    let find = |names: &[&str]| {
        headers
            .iter()
            .find(|header| {
                let header = header.to_lowercase();
                names.iter().any(|name| header.contains(name))
            })
            .cloned()
            .unwrap_or_default()
    };
    let billing_column = find(&["billing", "billed", "payment date", "支払日"]);
    let is_billing =
        |index: usize| !billing_column.is_empty() && headers.get(index) == Some(&billing_column);
    let find_date = |skip_billing: bool| {
        samples.iter().find_map(|record| {
            record.iter().enumerate().find_map(|(date_index, value)| {
                if skip_billing && is_billing(date_index) {
                    return None;
                }
                parse_date(value, None).ok()?;
                let description_index = record
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != date_index && !is_billing(*index))
                    .max_by_key(|(_, value)| value.chars().count())?
                    .0;
                Some((
                    headers[date_index].clone(),
                    headers[description_index].clone(),
                ))
            })
        })
    };
    // The billing date is only the transaction date when there is no other date.
    let (date_column, description_column) = find_date(true)
        .or_else(|| find_date(false))
        .unwrap_or_default();
    let date_formats = if date_column.is_empty() {
        Vec::new()
    } else {
        let index = headers
            .iter()
            .position(|header| header == &date_column)
            .unwrap();
        let values: Vec<_> = samples
            .iter()
            .filter_map(|record| record.get(index))
            .collect();
        let matching: Vec<_> = [
            ("ymd", "YYYY-MM-DD"),
            ("ydm", "YYYY-DD-MM"),
            ("dmy", "DD.MM.YYYY"),
            ("mdy", "MM.DD.YYYY"),
        ]
        .into_iter()
        .filter(|(format, _)| {
            values
                .iter()
                .all(|value| parse_date(value, Some(format)).is_ok())
        })
        .collect();
        if matching.len() > 1 {
            matching
                .into_iter()
                .map(|(value, label)| DateFormatOption {
                    value: value.to_string(),
                    label: label.to_string(),
                })
                .collect()
        } else {
            Vec::new()
        }
    };

    let account_column = if samples.iter().any(|record| {
        record
            .get(
                headers
                    .iter()
                    .position(|header| header == &description_column)
                    .unwrap_or(0),
            )
            .is_some_and(is_account_heading)
    }) {
        ACCOUNT_HEADING.to_string()
    } else {
        headers
            .iter()
            .find(|header| {
                let header = header.to_lowercase();
                (header.contains("account") || header == "konto")
                    && !header.contains("inn ")
                    && !header.contains("ut ")
            })
            .cloned()
            .unwrap_or_default()
    };

    Ok(ColumnSuggestions {
        billing_column,
        category_column: find(&["category", "kategori"]),
        expense_column: find(&[
            "expense",
            "debit",
            "kostnad",
            "withdrawal",
            "ut",
            "ご利用金額",
        ]),
        income_column: find(&["income", "credit", "deposit", "inn"]),
        account_column,
        date_column,
        date_formats,
        description_column,
    })
}

pub async fn import_csv_file(
    pool: &Pool,
    user: &User,
    household_id: i64,
    path: &Path,
    mapping: ColumnMapping,
) -> Result<ImportResult, String> {
    if mapping.date_column.trim().is_empty()
        || mapping.description_column.trim().is_empty()
        || (mapping.income_column.trim().is_empty() && mapping.expense_column.trim().is_empty())
    {
        return Err("Date, description, and at least one amount column are required".to_string());
    }

    let mut reader = csv_reader(path, detect_delimiter(path)?)?;
    let headers = reader.headers().map_err(|err| err.to_string())?.clone();
    let mapping = mapping.with_header_map(
        headers
            .iter()
            .enumerate()
            .map(|(index, header)| (header.to_owned(), index))
            .collect(),
    );
    let rules = ImportRule::all(pool, household_id)
        .await
        .map_err(|err| err.to_string())?;
    let multiplier = mapping
        .currency_multiplier
        .as_deref()
        .unwrap_or("1")
        .parse::<f64>()
        .map_err(|_| "Currency multiplier must be a number".to_string())?;
    if !multiplier.is_finite() {
        return Err("Currency multiplier must be finite".to_string());
    }

    let mut result = ImportResult {
        total_rows: 0,
        successful: 0,
        updated: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    let mut account_heading = None;
    let mut claimed = Vec::new();
    for (index, record) in reader.records().enumerate() {
        let row_number = index + 2;
        let record = match record {
            Ok(record) => record,
            Err(err) => {
                result.total_rows += 1;
                result.errors.push(ImportError {
                    row_number,
                    row_data: "Unable to read row".to_string(),
                    error: err.to_string(),
                });
                continue;
            }
        };

        if mapping.account_column.as_deref() == Some(ACCOUNT_HEADING) {
            if let Some(name) = mapping
                .value(&record, &mapping.description_column)
                .ok()
                .and_then(account_heading_name)
            {
                account_heading = Some(name.to_string());
                continue;
            }
        }
        if is_ignorable_row(&record, &headers, &mapping) {
            continue;
        }
        result.total_rows += 1;

        match import_row(
            pool,
            user,
            household_id,
            &record,
            &mapping,
            account_heading.as_deref(),
            &rules,
            multiplier,
            &mut claimed,
        )
        .await
        {
            Ok(ImportRow::Imported) => result.successful += 1,
            Ok(ImportRow::Updated) => result.updated += 1,
            Ok(ImportRow::Skipped) => result.skipped += 1,
            Ok(ImportRow::NoAmount) => result.errors.push(ImportError {
                row_number,
                row_data: describe_row(&record, &headers),
                error: "No valid amount found".to_string(),
            }),
            Err(error) => result.errors.push(ImportError {
                row_number,
                row_data: describe_row(&record, &headers),
                error,
            }),
        }
    }
    Ok(result)
}

/// Outcome of a row, ordered by what to report when its amounts have different outcomes.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ImportRow {
    NoAmount,
    Skipped,
    Updated,
    Imported,
}

/// Imports the amounts of a row. `claimed` has the ids of the transactions that earlier rows in the
/// file account for, so identical rows become separate transactions.
async fn import_row(
    pool: &Pool,
    user: &User,
    household_id: i64,
    record: &StringRecord,
    mapping: &ColumnMapping,
    account_heading: Option<&str>,
    rules: &[ImportRule],
    multiplier: f64,
    claimed: &mut Vec<i64>,
) -> Result<ImportRow, String> {
    let date_format = mapping
        .date_format
        .as_deref()
        .filter(|format| !format.is_empty());
    let date = normalize_date(mapping.value(record, &mapping.date_column)?, date_format)?;
    let billed_at = mapping
        .optional_value(record, mapping.billing_column.as_deref())
        .map(|value| normalize_date(value, date_format))
        .transpose()
        .map_err(|err| format!("Billing date: {err}"))?;
    let description = mapping.value(record, &mapping.description_column)?.trim();
    if description.is_empty() {
        return Err("Description is empty".to_string());
    }

    let account_name = account_heading
        .or_else(|| mapping.optional_value(record, mapping.account_column.as_deref()))
        .or_else(|| {
            mapping
                .account_fixed_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
        });
    let mut account_id = if let Some(name) = account_name {
        account_id(pool, household_id, user.id, name).await?
    } else {
        0
    };
    let category_name = mapping.optional_value(record, mapping.category_column.as_deref());
    let mut category_id = if let Some(name) = category_name {
        Some(category_id(pool, household_id, name).await?)
    } else {
        None
    };

    for rule in rules {
        let matches_description = rule
            .match_description
            .as_deref()
            .is_some_and(|needle| description.to_lowercase().contains(&needle.to_lowercase()));
        let matches_account = rule.match_account.as_deref().is_some_and(|needle| {
            account_name.is_some_and(|name| name.to_lowercase().contains(&needle.to_lowercase()))
        });
        if matches_description || matches_account {
            if account_id == 0 {
                account_id = rule.account_id.unwrap_or_default();
            }
            if category_id.is_none() {
                category_id = rule.category_id;
            }
        }
    }
    if account_id == 0 {
        return Err("No account selected or matched by an import rule".to_string());
    }

    let mut result = ImportRow::NoAmount;
    for (column, kind) in [
        (&mapping.income_column, "income"),
        (&mapping.expense_column, "expense"),
    ] {
        let Some(raw) = mapping.optional_value(record, Some(column)) else {
            continue;
        };
        let original_amount = normalize_amount(raw)?;
        let transaction_type = if original_amount >= 0.0 {
            kind
        } else if kind == "income" {
            "expense"
        } else {
            "income"
        };
        let amount = scaled_amount(original_amount, multiplier)?;
        let claimed_ids = serde_json::to_string(claimed).map_err(|err| err.to_string())?;
        let inserted = sqlx::query_scalar::<_, i64>(
            "insert into transactions (user_id, imported_by_user_id, account_id, category_id, type, amount, original_amount, description, source, processed_at, billed_at)
             select ?, ?, ?, ?, ?, ?, ?, ?, 'csv', ?, ?
             where not exists (select 1 from transactions where source = 'csv' and account_id = ? and processed_at = ? and type = ? and amount = ? and description = ? and id not in (select value from json_each(?)))
             returning id",
        )
        .bind(user.id)
        .bind(user.id)
        .bind(account_id)
        .bind(category_id)
        .bind(transaction_type)
        .bind(amount)
        .bind(original_amount)
        .bind(description)
        .bind(&date)
        .bind(&billed_at)
        .bind(account_id)
        .bind(&date)
        .bind(transaction_type)
        .bind(amount)
        .bind(description)
        .bind(&claimed_ids)
        .fetch_optional(pool)
        .await
        .map_err(|err| err.to_string())?;
        let outcome = if let Some(id) = inserted {
            claimed.push(id);
            ImportRow::Imported
        } else {
            // Prefer the same billing date, so identical purchases billed apart keep their own.
            let (id, stored_billed_at) = sqlx::query_as::<_, (i64, Option<String>)>(
                "select id, billed_at from transactions
                 where source = 'csv' and account_id = ? and processed_at = ? and type = ? and amount = ? and description = ? and id not in (select value from json_each(?))
                 order by billed_at is ? desc, billed_at is null desc, id
                 limit 1",
            )
            .bind(account_id)
            .bind(&date)
            .bind(transaction_type)
            .bind(amount)
            .bind(description)
            .bind(&claimed_ids)
            .bind(&billed_at)
            .fetch_one(pool)
            .await
            .map_err(|err| err.to_string())?;
            claimed.push(id);
            if billed_at.is_some() && billed_at != stored_billed_at {
                sqlx::query("update transactions set billed_at = ? where id = ?")
                    .bind(&billed_at)
                    .bind(id)
                    .execute(pool)
                    .await
                    .map_err(|err| err.to_string())?;
                ImportRow::Updated
            } else {
                // Without a billing date in the file, the stored one is kept.
                ImportRow::Skipped
            }
        };
        result = result.max(outcome);
    }
    Ok(result)
}

/// Formats the non-empty cells of a row as `Column: value` for error messages.
fn describe_row(record: &StringRecord, headers: &StringRecord) -> String {
    record
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            if value.is_empty() {
                return None;
            }
            match headers.get(index).map(str::trim) {
                Some(header) if !header.is_empty() => Some(format!("{header}: {value}")),
                _ => Some(value),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Repeated header rows and rows without a date (such as empty rows, account
/// headings and totals) carry no transaction, so they should not be reported
/// as invalid.
fn is_ignorable_row(
    record: &StringRecord,
    headers: &StringRecord,
    mapping: &ColumnMapping,
) -> bool {
    let is_header = record
        .iter()
        .map(str::trim)
        .eq(headers.iter().map(str::trim));
    let has_empty_date = mapping
        .value(record, &mapping.date_column)
        .is_ok_and(|date| date.trim().is_empty());
    is_header || has_empty_date
}

fn is_account_heading(value: &str) -> bool {
    account_heading_name(value).is_some()
}

fn account_heading_name(value: &str) -> Option<&str> {
    value
        .trim()
        .strip_prefix('【')?
        .strip_suffix('】')
        .map(str::trim)
}

async fn account_id(
    pool: &Pool,
    household_id: i64,
    user_id: i64,
    name: &str,
) -> Result<i64, String> {
    if let Some(id) =
        sqlx::query_scalar::<_, i64>("select id from accounts where household_id = ? and name = ?")
            .bind(household_id)
            .bind(name)
            .fetch_optional(pool)
            .await
            .map_err(|err| err.to_string())?
    {
        return Ok(id);
    }
    sqlx::query("insert into accounts (user_id, household_id, name, friendly) values (?, ?, ?, ?)")
        .bind(user_id)
        .bind(household_id)
        .bind(name)
        .bind(name)
        .execute(pool)
        .await
        .map(|result| result.last_insert_rowid())
        .map_err(|err| err.to_string())
}

async fn category_id(pool: &Pool, household_id: i64, name: &str) -> Result<i64, String> {
    if let Some(id) = sqlx::query_scalar::<_, i64>(
        "select id from categories where household_id = ? and name = ?",
    )
    .bind(household_id)
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?
    {
        return Ok(id);
    }
    sqlx::query("insert into categories (household_id, name) values (?, ?)")
        .bind(household_id)
        .bind(name)
        .execute(pool)
        .await
        .map(|result| result.last_insert_rowid())
        .map_err(|err| err.to_string())
}

fn normalize_amount(value: &str) -> Result<f64, String> {
    let amount = value
        .trim()
        .replace([',', '$'], "")
        .parse::<f64>()
        .map_err(|_| format!("Invalid amount: {value}"))?;
    if amount.is_finite() {
        Ok(amount)
    } else {
        Err(format!("Invalid amount: {value}"))
    }
}

fn scaled_amount(amount: f64, multiplier: f64) -> Result<f64, String> {
    let scaled = (amount * multiplier).abs();
    scaled
        .is_finite()
        .then_some(scaled)
        .ok_or_else(|| "Amount is outside the supported range".to_string())
}

fn detect_delimiter(path: &Path) -> Result<u8, String> {
    let text = csv_text(fs::read(path).map_err(|err| err.to_string())?)?;
    let mut best = (b',', 0);
    for delimiter in [b',', b';', b'\t', b'|'] {
        let columns = ReaderBuilder::new()
            .delimiter(delimiter)
            .has_headers(false)
            .flexible(true)
            .from_reader(Cursor::new(&text))
            .records()
            .filter_map(Result::ok)
            .map(|record| record.len())
            .max()
            .unwrap_or_default();
        if columns > best.1 {
            best = (delimiter, columns);
        }
    }
    Ok(best.0)
}

fn csv_reader(path: &Path, delimiter: u8) -> Result<csv::Reader<Cursor<String>>, String> {
    let text = csv_text(fs::read(path).map_err(|err| err.to_string())?)?;
    Ok(ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(true)
        .flexible(true)
        .from_reader(Cursor::new(table_csv(text, delimiter)?)))
}

fn table_csv(text: String, delimiter: u8) -> Result<String, String> {
    let mut source = ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .flexible(true)
        .from_reader(Cursor::new(text));
    let mut records = Vec::new();
    let mut first_widest = 0;
    let mut widest = 0;
    for record in source.records() {
        let record = record.map_err(|err| err.to_string())?;
        if record.len() > widest {
            widest = record.len();
            first_widest = records.len();
        }
        records.push(record);
    }
    let mut csv = csv::WriterBuilder::new()
        .delimiter(delimiter)
        .from_writer(Vec::new());
    for record in records
        .into_iter()
        .skip(first_widest)
        .filter(|record| record.len() == widest)
    {
        csv.write_record(record.iter())
            .map_err(|err| err.to_string())?;
    }
    String::from_utf8(csv.into_inner().map_err(|err| err.to_string())?)
        .map_err(|err| err.to_string())
}

fn csv_text(bytes: Vec<u8>) -> Result<String, String> {
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            let bytes = error.into_bytes();
            let (text, _, had_errors) = SHIFT_JIS.decode(&bytes);
            if had_errors {
                return Err("CSV must be valid UTF-8 or Shift_JIS".to_string());
            }
            text.into_owned()
        }
    }
    .replace("\r\n", "\n")
    .replace('\r', "\n");
    Ok(text)
}

/// Rewrites East Asian date notations (such as `２０２６年１月１３日（火）` or
/// `令和8年1月13日`) into a plain `2026-1-13` form understood by
/// [`normalize_date`].
fn clean_date_value(value: &str) -> String {
    let value: String = value
        .chars()
        .map(|character| match character {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(character as u32 - 0xFEE0).unwrap(),
            '\u{3000}' => ' ',
            _ => character,
        })
        .collect();
    let value = value.split('(').next().unwrap_or_default().trim();

    let mut value = value.to_string();
    for (era, offset) in [("令和", 2018), ("平成", 1988), ("昭和", 1925)] {
        let Some(rest) = value.strip_prefix(era) else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some((year, rest)) = rest.split_once('年') {
            let year = year.trim();
            let year = if year == "元" {
                Some(1)
            } else {
                year.parse::<i32>().ok()
            };
            if let Some(year) = year.filter(|year| *year > 0) {
                value = format!("{}年{rest}", year + offset);
            }
        }
        break;
    }

    let value: String = value
        .replace(['年', '月', '년', '월'], "-")
        .replace(['日', '일'], "")
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    value.trim_end_matches(['-', '.', '/']).to_string()
}

fn normalize_date(value: &str, format: Option<&str>) -> Result<String, String> {
    let value = clean_date_value(value);
    let value = value.as_str();
    if value.is_empty() {
        return Err("Date is empty".to_string());
    }
    let parts: Vec<_> = value
        .split(|character: char| matches!(character, '.' | '/' | '-'))
        .collect();
    if parts.len() != 3 || parts.iter().any(|part| part.is_empty()) {
        return Err(format!("Invalid date format: {value}"));
    }

    let numbers: Vec<u32> = parts
        .iter()
        .map(|part| {
            part.parse()
                .map_err(|_| format!("Invalid date format: {value}"))
        })
        .collect::<Result<_, _>>()?;
    let (year, first, second, year_first) = if parts[0].len() == 4 {
        (numbers[0], numbers[1], numbers[2], true)
    } else if parts[2].len() == 4 {
        (numbers[2], numbers[0], numbers[1], false)
    } else {
        return Err(format!("Invalid date format: {value}"));
    };

    let (year, month, day) = if let Some(format) = format {
        match format {
            "ymd" => (numbers[0], numbers[1], numbers[2]),
            "ydm" => (numbers[0], numbers[2], numbers[1]),
            "dmy" => (numbers[2], numbers[1], numbers[0]),
            "mdy" => (numbers[2], numbers[0], numbers[1]),
            _ => return Err(format!("Unknown date format: {format}")),
        }
    } else {
        let (month, day) = if year_first {
            // YYYY-MM-DD is the default; YYYY-DD-MM is recognized when the
            // supposed month is greater than 12.
            if first > 12 && first <= 31 {
                (second, first)
            } else {
                (first, second)
            }
        } else {
            // DD.MM.YYYY is the default; MM.DD.YYYY is recognized when the
            // supposed month is greater than 12.
            if second > 12 && second <= 31 {
                (first, second)
            } else {
                (second, first)
            }
        };
        (year, month, day)
    };

    NaiveDate::from_ymd_opt(year as i32, month, day)
        .map(|date| date.format("%Y-%m-%d").to_string())
        .ok_or_else(|| format!("Invalid date value: {value}"))
}

fn parse_date(value: &str, format: Option<&str>) -> Result<String, String> {
    normalize_date(value, format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_common_csv_values() {
        assert_eq!(normalize_amount("$1,234.50").unwrap(), 1234.5);
        assert!(normalize_amount("NaN").is_err());
        assert!(normalize_amount("inf").is_err());
        assert!(scaled_amount(f64::MAX, 2.0).is_err());
        assert_eq!(normalize_date("2026/9/2", None).unwrap(), "2026-09-02");
        assert_eq!(normalize_date("02.09.2026", None).unwrap(), "2026-09-02");
        assert_eq!(normalize_date("2026-31-01", None).unwrap(), "2026-01-31");
        assert_eq!(normalize_date("01.31.2026", None).unwrap(), "2026-01-31");
        assert_eq!(
            normalize_date("01.02.2026", Some("mdy")).unwrap(),
            "2026-01-02"
        );
        assert!(normalize_date("not-a-date", None).is_err());
    }

    #[test]
    fn normalizes_japanese_dates() {
        for value in [
            "2026年1月13日",
            "2026年01月13日",
            "2026年 1月 13日",
            "2026 年 1 月 13 日",
            "２０２６年１月１３日",
            "2026年1月13日(火)",
            "2026年1月13日（火）",
            "2026/01/13(火)",
            "2026/01/13 (Tue)",
            "２０２６／０１／１３",
            "令和8年1月13日",
            "令和８年１月１３日（火）",
            "2026년 1월 13일",
        ] {
            assert_eq!(
                normalize_date(value, None).unwrap(),
                "2026-01-13",
                "{value}"
            );
        }
        assert_eq!(
            normalize_date("令和元年5月1日", None).unwrap(),
            "2019-05-01"
        );
        assert_eq!(
            normalize_date("平成31年4月30日", None).unwrap(),
            "2019-04-30"
        );
        assert!(normalize_date("令和年1月13日", None).is_err());
        assert!(normalize_date("2026年13月40日", None).is_err());
    }

    #[test]
    fn decodes_shift_jis_csv() {
        let (encoded, _, _) = SHIFT_JIS.encode("利用日,利用内容\r2024/11/1,東京ガス\r");
        assert_eq!(
            csv_text(encoded.into_owned()).unwrap(),
            "利用日,利用内容\n2024/11/1,東京ガス\n"
        );
    }

    #[test]
    fn skips_csv_preamble_before_widest_table() {
        let table = table_csv(
            "Card statement\nCard,Number\nGold,1234\nDate,Description,Amount\n2024/11/1,Coffee,500\nFooter\n"
                .into(),
            b',',
        )
        .unwrap();
        assert!(table.starts_with("Date,Description,Amount\n2024/11/1,Coffee,500\n"));
        assert!(!table.contains("Footer"));
    }

    #[tokio::test]
    async fn skips_duplicate_imported_transactions() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        let user = User {
            id: 1,
            ..Default::default()
        };
        sqlx::query("insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'user@example.com', 'User', 'test', 'user')")
            .execute(&pool).await.unwrap();
        sqlx::query("insert into households (id, name) values (1, 'Home')")
            .execute(&pool)
            .await
            .unwrap();
        let mapping = ColumnMapping {
            csrf_token: String::new(),
            file_id: String::new(),
            date_column: "Date".into(),
            date_format: None,
            billing_column: None,
            income_column: String::new(),
            expense_column: "Amount".into(),
            description_column: "Description".into(),
            account_column: Some("Account".into()),
            account_fixed_name: None,
            category_column: None,
            currency_multiplier: None,
            header_map: [
                ("Date".into(), 0),
                ("Description".into(), 1),
                ("Amount".into(), 2),
                ("Account".into(), 3),
            ]
            .into(),
        };
        let record = StringRecord::from(vec!["2026-01-01", "Coffee", "10", "Checking"]);

        assert_eq!(
            import_row(
                &pool,
                &user,
                1,
                &record,
                &mapping,
                None,
                &[],
                1.0,
                &mut Vec::new()
            )
            .await
            .unwrap(),
            ImportRow::Imported
        );
        assert_eq!(
            import_row(
                &pool,
                &user,
                1,
                &record,
                &mapping,
                None,
                &[],
                1.0,
                &mut Vec::new()
            )
            .await
            .unwrap(),
            ImportRow::Skipped
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("select count(*) from transactions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn ignores_rows_without_transactions() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        let user = User {
            id: 1,
            ..Default::default()
        };
        sqlx::query("insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'user@example.com', 'User', 'test', 'user')")
            .execute(&pool).await.unwrap();
        sqlx::query("insert into households (id, name) values (1, 'Home')")
            .execute(&pool)
            .await
            .unwrap();
        let path = std::env::temp_dir().join(format!(
            "budget2-csv-ignored-rows-test-{}.csv",
            std::process::id()
        ));
        fs::write(
            &path,
            "Date,Description,Amount\n,【Card A】,\n2026-01-01,Coffee,10\n,,\n \u{3000}, ,\n Date,Description ,Amount\n,【Card B】,\nbad,Tea,20\n,Total,30\n",
        )
        .unwrap();
        let mapping = ColumnMapping {
            csrf_token: String::new(),
            file_id: String::new(),
            date_column: "Date".into(),
            date_format: None,
            billing_column: None,
            income_column: String::new(),
            expense_column: "Amount".into(),
            description_column: "Description".into(),
            account_column: None,
            account_fixed_name: Some("Checking".into()),
            category_column: None,
            currency_multiplier: None,
            header_map: HashMap::new(),
        };
        let result = import_csv_file(&pool, &user, 1, &path, mapping).await;
        fs::remove_file(&path).unwrap();
        let result = result.unwrap();

        // Rows without a date are ignored, but invalid dates must still be reported.
        let error_rows: Vec<_> = result.errors.iter().map(|err| err.row_number).collect();
        assert_eq!(error_rows, [8]);
        assert_eq!(result.successful, 1);
        assert_eq!(result.total_rows, 2);
    }

    /// Imports a file with billing dates, and returns the updated, skipped, successful and failed row counts.
    async fn import_billed(
        pool: &Pool,
        billing_column: Option<&str>,
        rows: &str,
    ) -> (usize, usize, usize, usize) {
        let path = std::env::temp_dir().join(format!(
            "budget2-csv-billing-test-{}-{:?}.csv",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::write(&path, format!("Date,Billed,Description,In,Out\n{rows}\n")).unwrap();
        let mapping = ColumnMapping {
            csrf_token: String::new(),
            file_id: String::new(),
            date_column: "Date".into(),
            date_format: None,
            billing_column: billing_column.map(str::to_owned),
            income_column: "In".into(),
            expense_column: "Out".into(),
            description_column: "Description".into(),
            account_column: None,
            account_fixed_name: Some("Card".into()),
            category_column: None,
            currency_multiplier: None,
            header_map: HashMap::new(),
        };
        let user = User {
            id: 1,
            ..Default::default()
        };
        let result = import_csv_file(pool, &user, 1, &path, mapping).await;
        fs::remove_file(&path).unwrap();
        let result = result.unwrap();
        (
            result.updated,
            result.skipped,
            result.successful,
            result.errors.len(),
        )
    }

    #[tokio::test]
    async fn reimporting_updates_the_billing_date() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'user@example.com', 'User', 'test', 'user')",
            "insert into households (id, name) values (1, 'Home')",
            "insert into categories (id, household_id, name) values (1, 1, 'Food')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        let january = "2025-12-03,2026/1/10,Coffee,,10";
        let february = "2025-12-03,2026/2/10,Coffee,,10";
        let empty = "2025-12-03, ,Coffee,,10";
        let invalid = "2025-12-03,soon,Coffee,,10";

        // The steps build on each other, since they import the same transaction.
        for (step, column, row, expected, billed_at) in [
            ("new", None, january, (0, 0, 1, 0), None),
            (
                "set",
                Some("Billed"),
                january,
                (1, 0, 0, 0),
                Some("2026-01-10"),
            ),
            (
                "same",
                Some("Billed"),
                january,
                (0, 1, 0, 0),
                Some("2026-01-10"),
            ),
            (
                "change",
                Some("Billed"),
                february,
                (1, 0, 0, 0),
                Some("2026-02-10"),
            ),
            ("no column", None, january, (0, 1, 0, 0), Some("2026-02-10")),
            (
                "blank column",
                Some(""),
                january,
                (0, 1, 0, 0),
                Some("2026-02-10"),
            ),
            (
                "empty cell",
                Some("Billed"),
                empty,
                (0, 1, 0, 0),
                Some("2026-02-10"),
            ),
            (
                "invalid",
                Some("Billed"),
                invalid,
                (0, 0, 0, 1),
                Some("2026-02-10"),
            ),
        ] {
            assert_eq!(import_billed(&pool, column, row).await, expected, "{step}");
            if step == "new" {
                sqlx::query("update transactions set category_id = 1")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let rows = sqlx::query_as::<_, (String, Option<String>, i64)>(
                "select processed_at, billed_at, category_id from transactions",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            let expected = ("2025-12-03".into(), billed_at.map(str::to_owned), 1);
            assert_eq!(rows, [expected], "{step}");
        }
    }

    #[tokio::test]
    async fn imports_the_billing_date_of_new_transactions() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'user@example.com', 'User', 'test', 'user')",
            "insert into households (id, name) values (1, 'Home')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        let coffee = "2025-12-03,2026-01-10,Coffee,,10";
        assert_eq!(
            import_billed(&pool, Some("Billed"), coffee).await,
            (0, 0, 1, 0)
        );
        // Only the income is new, which counts as an imported row.
        let refund = "2025-12-03,2026-01-10,Coffee,4,10";
        assert_eq!(
            import_billed(&pool, Some("Billed"), refund).await,
            (0, 0, 1, 0)
        );
        // An unchanged expense does not hide that the income was updated.
        sqlx::query("update transactions set billed_at = null where type = 'income'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            import_billed(&pool, Some("Billed"), refund).await,
            (1, 0, 0, 0)
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("select billed_at from transactions")
                .fetch_all(&pool)
                .await
                .unwrap(),
            ["2026-01-10", "2026-01-10"]
        );
    }

    #[tokio::test]
    async fn imports_identical_rows_once_per_row() {
        let coffee = "2025-12-03,2026-01-10,Coffee,,10";
        let later = "2025-12-03,2026-02-10,Coffee,,10";
        let refund = "2025-12-03,2026-01-10,Coffee,,-10";
        let twice = format!("{coffee}\n{coffee}");
        let january = Some("2026-01-10".to_string());
        let february = Some("2026-02-10".to_string());

        // Each step is the billing column, the rows and the expected result.
        for (name, steps, billed_at) in [
            (
                "identical",
                vec![
                    (Some("Billed"), twice.clone(), (0, 0, 2, 0)),
                    (Some("Billed"), twice.clone(), (0, 2, 0, 0)),
                    (Some("Billed"), coffee.to_string(), (0, 1, 0, 0)),
                ],
                vec![january.clone(), january.clone()],
            ),
            (
                "one copy stored",
                vec![
                    (None, coffee.to_string(), (0, 0, 1, 0)),
                    (Some("Billed"), twice.clone(), (1, 0, 1, 0)),
                    (Some("Billed"), twice.clone(), (0, 2, 0, 0)),
                ],
                vec![january.clone(), january.clone()],
            ),
            (
                "different billing dates",
                vec![
                    (Some("Billed"), format!("{coffee}\n{later}"), (0, 0, 2, 0)),
                    (Some("Billed"), format!("{coffee}\n{later}"), (0, 2, 0, 0)),
                    (Some("Billed"), format!("{later}\n{coffee}"), (0, 2, 0, 0)),
                ],
                vec![january.clone(), february],
            ),
            (
                "charges and refunds",
                vec![
                    (
                        Some("Billed"),
                        format!("{twice}\n{refund}\n{refund}"),
                        (0, 0, 4, 0),
                    ),
                    (
                        Some("Billed"),
                        format!("{twice}\n{refund}\n{refund}"),
                        (0, 4, 0, 0),
                    ),
                ],
                vec![january; 4],
            ),
        ] {
            let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
            for statement in [
                "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'user@example.com', 'User', 'test', 'user')",
                "insert into households (id, name) values (1, 'Home')",
            ] {
                sqlx::query(statement).execute(&pool).await.unwrap();
            }
            for (step, (column, rows, expected)) in steps.into_iter().enumerate() {
                assert_eq!(
                    import_billed(&pool, column, &rows).await,
                    expected,
                    "{name}, step {step}"
                );
            }
            let stored = sqlx::query_scalar::<_, Option<String>>(
                "select billed_at from transactions order by id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(stored, billed_at, "{name}");
        }
    }

    #[test]
    fn suggests_the_transaction_date_over_the_billing_date() {
        for (headers, row, expected) in [
            (
                "お支払日,ご利用店名,ご利用日",
                "2026年7月10日,Cafe,2026年5月6日",
                "ご利用日",
            ),
            (
                "Billing date,Description,Date",
                "2026-07-10,Cafe,2026-05-06",
                "Date",
            ),
            // The billing date is better than nothing.
            (
                "Payment date,Description,Out",
                "2026-07-10,Coffee shop,10",
                "Payment date",
            ),
        ] {
            let path = std::env::temp_dir().join(format!(
                "budget2-csv-suggest-date-test-{}.csv",
                std::process::id()
            ));
            fs::write(&path, format!("{headers}\n{row}\n")).unwrap();
            let suggestions = suggest_columns(&path);
            fs::remove_file(&path).unwrap();
            let suggestions = suggestions.unwrap();
            assert_eq!(suggestions.date_column, expected, "{headers}");
            assert!(
                suggestions.description_column.starts_with("Description")
                    || suggestions.description_column == "ご利用店名",
                "{headers}"
            );
        }
    }

    #[test]
    fn suggests_the_billing_column() {
        for (headers, expected) in [
            ("ご利用日,ご利用店名,お支払日", "お支払日"),
            ("Date,Description,Billing date", "Billing date"),
            ("Date,Description,Posted", ""),
        ] {
            let path = std::env::temp_dir().join(format!(
                "budget2-csv-suggest-billing-test-{}.csv",
                std::process::id()
            ));
            fs::write(
                &path,
                format!("{headers}\n2025/08/01,Coffee shop,2025/09/10\n"),
            )
            .unwrap();
            let suggestions = suggest_columns(&path).unwrap();
            fs::remove_file(&path).unwrap();
            assert_eq!(suggestions.billing_column, expected, "{headers}");
        }
    }

    #[test]
    fn describes_rows_in_a_readable_format() {
        let headers = StringRecord::from(vec!["Date", "Shop", "", "Note"]);
        let record = StringRecord::from(vec![
            "",
            " Coffee ",
            "10",
            "（内消費税\u{3000}\u{3000}\u{3000}－８円）",
        ]);
        assert_eq!(
            describe_row(&record, &headers),
            "Shop: Coffee · 10 · Note: （内消費税 －８円）"
        );
    }

    #[test]
    fn reports_missing_date() {
        assert_eq!(normalize_date(" ", None).unwrap_err(), "Date is empty");
    }

    #[test]
    fn recognizes_bracketed_account_headings() {
        assert_eq!(
            account_heading_name(" 【兼松　美保子　様】 "),
            Some("兼松　美保子　様")
        );
        assert_eq!(account_heading_name("Coffee shop"), None);
    }

    #[test]
    fn suggests_date_and_description_from_values() {
        let path = std::env::temp_dir().join(format!(
            "budget2-csv-suggest-values-test-{}.csv",
            std::process::id()
        ));
        fs::write(
            &path,
            "A,B,C\n2025/08/01,A longer transaction description,500\n",
        )
        .unwrap();
        let suggestions = suggest_columns(&path).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(suggestions.date_column, "A");
        assert_eq!(suggestions.description_column, "B");
    }

    #[test]
    fn suggests_japanese_statement_columns_and_headings() {
        let path =
            std::env::temp_dir().join(format!("budget2-csv-test-{}.csv", std::process::id()));
        fs::write(
            &path,
            "ご利用日,ご利用店名,ご利用金額（円）\n,【兼松　美保子　様】,\n2025年8月1日,Coffee,500\n",
        )
        .unwrap();
        let suggestions = suggest_columns(&path).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(suggestions.date_column, "ご利用日");
        assert_eq!(suggestions.description_column, "ご利用店名");
        assert_eq!(suggestions.expense_column, "ご利用金額（円）");
        assert_eq!(suggestions.account_column, ACCOUNT_HEADING);
    }
}
