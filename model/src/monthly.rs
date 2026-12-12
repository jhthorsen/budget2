use super::transactions::{date_period, format_amount, report_months};
use super::{Dashboard, DateFilter, DateType, Pool, Role};
use chrono::{Months, NaiveDate};
use std::collections::HashMap;

/// Kind of transactions summed in a monthly table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionType {
    Income,
    Expense,
}

impl TransactionType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Income => "income",
            Self::Expense => "expense",
        }
    }
}

/// Income or expenses per account and month, for the accounts that have any.
#[derive(Debug, Default)]
pub struct MonthlyTable {
    /// Columns, ordered by name.
    pub accounts: Vec<MonthlyAccount>,
    /// Rows, newest first.
    pub months: Vec<MonthlyRow>,
    /// Date filter matching the whole table.
    pub date: String,
}

/// One column in the monthly table.
#[derive(Debug)]
pub struct MonthlyAccount {
    /// Friendly account name, falling back to the account name; used by the transaction filter.
    pub name: String,
    pub total: MonthlyAmount,
    /// Total divided by the number of months in the table.
    pub average: f64,
}

impl MonthlyAccount {
    pub fn formatted_average(&self) -> String {
        signed_amount(self.average)
    }
}

/// One row in the monthly table.
#[derive(Debug)]
pub struct MonthlyRow {
    /// The month as `YYYY-MM`.
    pub label: String,
    /// Date filter matching the included days.
    pub date: String,
    /// Amounts in the same order as the accounts.
    pub amounts: Vec<MonthlyAmount>,
}

/// Sum of income or expenses, which is negative when refunds exceed the expenses.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct MonthlyAmount {
    pub amount: f64,
    /// Number of transactions in the sum.
    pub count: i64,
}

impl MonthlyAmount {
    /// True when displayed as zero.
    pub fn is_zero(&self) -> bool {
        format_amount(self.amount) == "0"
    }

    /// Tells how many transactions the amount consists of.
    pub fn tooltip(&self) -> String {
        let plural = if self.count == 1 { "" } else { "s" };
        format!("{} transaction{plural}", format_amount(self.count as f64))
    }
}

impl std::fmt::Display for MonthlyAmount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&signed_amount(self.amount))
    }
}

fn signed_amount(amount: f64) -> String {
    let formatted = format_amount(amount);
    if amount < 0.0 && formatted != "0" {
        format!("−{formatted}")
    } else {
        formatted
    }
}

impl MonthlyTable {
    /// Every month from the earliest until the latest transaction, as `YYYY-MM`.
    pub async fn available_months(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: Role,
        date_type: DateType,
    ) -> Result<Vec<String>, sqlx::Error> {
        let (first, last) = report_months(pool, household_id, viewer_id, role, date_type).await?;
        let mut months = Vec::new();
        let mut month = first;
        while month <= last {
            let Some((_, next)) = date_period(&month) else {
                break;
            };
            months.push(month);
            month = next.format("%Y-%m").to_string();
        }
        Ok(months)
    }

    /// Loads the months matched by the date filter, or the latest year when there is no valid filter.
    pub async fn load(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: Role,
        transaction_type: TransactionType,
        date_type: DateType,
        date: Option<&str>,
    ) -> Result<Self, sqlx::Error> {
        let (first, last) = report_months(pool, household_id, viewer_id, role, date_type).await?;
        let Some((start, end)) = included_days(&first, &last, date) else {
            return Ok(Self::default());
        };
        let (accounts, _) =
            Dashboard::transaction_filter_options(pool, household_id, viewer_id, role).await?;
        let date_column = date_type.column();
        let sums = sqlx::query_as::<_, (String, String, f64, i64)>(&format!(
            r#"select coalesce(nullif(a.friendly, ''), a.name) as account, substr({date_column}, 1, 7) as month, sum(t.amount) as amount, count(*) as count
            from transactions t join accounts a on a.id = t.account_id
            where a.household_id = ? and t.type = ?
              and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))
              and {date_column} >= ? and {date_column} < ?
            group by account, month"#,
        ))
        .bind(household_id)
        .bind(transaction_type.as_str())
        .bind(role.as_str())
        .bind(role.as_str())
        .bind(viewer_id)
        .bind(role.as_str())
        .bind(viewer_id)
        .bind(start.to_string())
        .bind(end.to_string())
        .fetch_all(pool)
        .await?;
        Ok(Self::build(accounts, sums, start, end))
    }

    /// Arranges `(account, month, amount, count)` sums for the days from `start` until `end`.
    fn build(
        accounts: Vec<String>,
        sums: Vec<(String, String, f64, i64)>,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Self {
        let mut by_account: HashMap<String, HashMap<String, MonthlyAmount>> = HashMap::new();
        for (account, month, amount, count) in sums {
            by_account
                .entry(account)
                .or_default()
                .insert(month, MonthlyAmount { amount, count });
        }
        let mut columns: Vec<_> = accounts
            .into_iter()
            .filter_map(|account| {
                let amounts = by_account.remove(&account)?;
                let total = MonthlyAmount {
                    amount: amounts.values().map(|sum| sum.amount).sum(),
                    count: amounts.values().map(|sum| sum.count).sum(),
                };
                Some((account, amounts, total))
            })
            .collect();
        columns.sort_by_cached_key(|(account, _, _)| name_sort_key(account));

        let mut months = Vec::new();
        let mut from = start;
        while from < end {
            let label = from.format("%Y-%m").to_string();
            let Some((_, month_end)) = date_period(&label) else {
                break;
            };
            let to = month_end.min(end);
            months.push(MonthlyRow {
                date: date_text(from, to),
                amounts: columns
                    .iter()
                    .map(|(_, amounts, _)| amounts.get(&label).copied().unwrap_or_default())
                    .collect(),
                label,
            });
            from = month_end;
        }
        months.reverse();

        let month_count = months.len().max(1) as f64;
        Self {
            accounts: columns
                .into_iter()
                .map(|(account, _, total)| MonthlyAccount {
                    name: account,
                    total,
                    average: total.amount / month_count,
                })
                .collect(),
            months,
            date: date_text(start, end),
        }
    }
}

/// Ignores case and character width, so `ＡＢＣ` is ordered as `abc`. Kana comes after latin letters,
/// and then kanji in Unicode order, since the reading is unknown.
fn name_sort_key(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '！'..='～' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        })
        .collect::<String>()
        .to_lowercase()
}

/// Returns the first day and the day after the last, limited to months with transactions.
fn included_days(first: &str, last: &str, date: Option<&str>) -> Option<(NaiveDate, NaiveDate)> {
    let (first, _) = date_period(first)?;
    let (last, last_end) = date_period(last)?;
    let (start, end) = match date.and_then(DateFilter::parse) {
        Some(filter) => (filter.start, filter.end),
        None => (last.checked_sub_months(Months::new(11)), None),
    };
    let start = start.map_or(first, |start| start.max(first));
    let end = end.map_or(last_end, |end| end.min(last_end));
    (start < end).then_some((start, end))
}

/// Shortest date filter for the days from `start` until `end`: a month, a day, or a range.
fn date_text(start: NaiveDate, end: NaiveDate) -> String {
    let month = start.format("%Y-%m").to_string();
    if date_period(&month) == Some((start, end)) {
        return month;
    }
    let last = end.pred_opt().unwrap_or(end);
    if start == last {
        return start.to_string();
    }
    format!("{start}..{last}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Dashboard, DateType, Role, TransactionFilters};

    async fn pool(transactions: &str) -> Pool {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'one@example.com', 'One', 'test', 'one'), (2, 'two@example.com', 'Two', 'test', 'two')",
            "insert into households (id, name) values (1, 'Family'), (2, 'Other')",
            "insert into accounts (id, user_id, household_id, name, friendly) values (1, 1, 1, 'Cash', ''), (2, 1, 1, 'Card-1', 'Card'), (3, 1, 1, 'Card-2', 'Card'), (4, 2, 1, 'Second', ''), (5, 1, 1, 'Unused', ''), (6, 2, 2, 'Outside', '')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        if !transactions.is_empty() {
            sqlx::query(&format!("insert into transactions (user_id, imported_by_user_id, account_id, type, amount, original_amount, description, processed_at) values {transactions}"))
                .execute(&pool)
                .await
                .unwrap();
        }
        pool
    }

    #[test]
    fn orders_account_columns_by_name() {
        let names = ["兼松", "ＴＨＯＲ", "visa", "ゴ", "Amex", "DNB"];
        // The sums are highest first, to not depend on the amounts.
        let sums = names
            .iter()
            .zip((1..=6).rev())
            .map(|(name, amount)| (name.to_string(), "2026-01".into(), f64::from(amount), 1))
            .collect();
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 2, 1).unwrap();
        let table = MonthlyTable::build(names.map(str::to_owned).into(), sums, start, end);

        let columns: Vec<_> = table
            .accounts
            .iter()
            .zip(&table.months[0].amounts)
            .map(|(account, sum)| (account.name.as_str(), sum.amount))
            .collect();
        assert_eq!(
            columns,
            [
                ("Amex", 2.0),
                ("DNB", 1.0),
                ("ＴＨＯＲ", 5.0),
                ("visa", 4.0),
                ("ゴ", 3.0),
                ("兼松", 6.0),
            ]
        );
    }

    const TRANSACTIONS: &str = "
        (1, 2, 1, 'expense', 10, 10, 'A', '2026-01-14'),
        (1, 1, 1, 'expense', 20, 20, 'B', '2026-01-15'),
        (1, 1, 2, 'expense', 100, 100, 'C', '2026-01-31'),
        (1, 1, 3, 'expense', 200, 200, 'D', '2026-03-10'),
        (1, 1, 1, 'expense', 5, 5, 'E', '2026-03-11'),
        (1, 1, 1, 'income', 9000, 9000, 'F', '2026-03-10'),
        (2, 2, 4, 'expense', 7, 7, 'G', '2026-04-30'),
        (2, 2, 6, 'expense', 5000, 5000, 'H', '2026-05-01')";

    async fn table(pool: &Pool, date: &str) -> MonthlyTable {
        let date = (!date.is_empty()).then_some(date);
        MonthlyTable::load(
            pool,
            1,
            1,
            Role::Manager,
            TransactionType::Expense,
            DateType::Processed,
            date,
        )
        .await
        .unwrap()
    }

    /// Bills some of the transactions, one of them in a month without transactions.
    async fn bill(pool: &Pool) {
        for statement in [
            "update transactions set billed_at = '2026-03-10' where description in ('A', 'B', 'C')",
            "update transactions set billed_at = '2026-06-10' where description in ('E', 'F')",
        ] {
            sqlx::query(statement).execute(pool).await.unwrap();
        }
    }

    /// Month label, link date, and amounts of each row.
    fn rows(table: &MonthlyTable) -> Vec<(&str, &str, Vec<f64>)> {
        table
            .months
            .iter()
            .map(|month| {
                (
                    month.label.as_str(),
                    month.date.as_str(),
                    month.amounts.iter().map(|amount| amount.amount).collect(),
                )
            })
            .collect()
    }

    /// Account name, total, and average of each column.
    fn columns(table: &MonthlyTable) -> Vec<(&str, f64, f64)> {
        table
            .accounts
            .iter()
            .map(|a| (a.name.as_str(), a.total.amount, a.average))
            .collect()
    }

    #[tokio::test]
    async fn sums_expenses_by_month_and_friendly_account_name() {
        let table = table(&pool(TRANSACTIONS).await, "2026-01..2026-03").await;
        assert_eq!(
            columns(&table),
            [("Card", 300.0, 100.0), ("Cash", 35.0, 35.0 / 3.0)]
        );
        assert_eq!(
            rows(&table),
            [
                ("2026-03", "2026-03", vec![200.0, 5.0]),
                ("2026-02", "2026-02", vec![0.0, 0.0]),
                ("2026-01", "2026-01", vec![100.0, 30.0]),
            ]
        );
    }

    #[tokio::test]
    async fn partial_months_link_to_the_included_days() {
        let pool = pool(TRANSACTIONS).await;
        let range = table(&pool, "2026-01-15..2026-03-10").await;
        assert_eq!(
            rows(&range),
            [
                ("2026-03", "2026-03-01..2026-03-10", vec![200.0, 0.0]),
                ("2026-02", "2026-02", vec![0.0, 0.0]),
                ("2026-01", "2026-01-15..2026-01-31", vec![100.0, 20.0]),
            ]
        );
        assert_eq!(range.date, "2026-01-15..2026-03-10");

        let day = table(&pool, "2026-03-10").await;
        assert_eq!(rows(&day), [("2026-03", "2026-03-10", vec![200.0])]);
    }

    #[tokio::test]
    async fn months_stay_within_the_recorded_transactions() {
        let pool = pool(TRANSACTIONS).await;
        for date in ["2026", "2020..2030", "..", "2026-01..", "..2026-12-15", ""] {
            let table = table(&pool, date).await;
            assert_eq!(table.months.len(), 4, "{date}");
            assert_eq!(table.date, "2026-01-01..2026-04-30", "{date}");
        }
    }

    #[tokio::test]
    async fn shows_the_latest_year_without_a_date() {
        let pool = pool(
            "(1, 1, 1, 'expense', 1, 1, 'Old', '2025-06-30'),
             (1, 1, 1, 'expense', 2, 2, 'First', '2025-07-01'),
             (1, 1, 1, 'expense', 4, 4, 'Last', '2026-06-02')",
        )
        .await;
        let table = table(&pool, "").await;
        assert_eq!(table.months.len(), 12);
        assert_eq!(columns(&table), [("Cash", 6.0, 0.5)]);
    }

    #[tokio::test]
    async fn lists_months_from_the_earliest_to_the_latest_transaction() {
        let pool_with_gap = pool(
            "(1, 1, 1, 'expense', 1, 1, 'First', '2025-11-30'),
             (1, 1, 1, 'income', 1, 1, 'Last', '2026-02-01')",
        )
        .await;
        let months = MonthlyTable::available_months(
            &pool_with_gap,
            1,
            1,
            Role::Manager,
            DateType::Processed,
        )
        .await
        .unwrap();
        assert_eq!(months, ["2025-11", "2025-12", "2026-01", "2026-02"]);

        let months = MonthlyTable::available_months(
            &pool("").await,
            1,
            1,
            Role::Manager,
            DateType::Processed,
        )
        .await
        .unwrap();
        assert!(months.is_empty());
    }

    #[tokio::test]
    async fn empty_without_spending() {
        let without_transactions = pool("").await;
        let with_transactions = pool(TRANSACTIONS).await;
        for (pool, date) in [
            (&without_transactions, ""),
            (&without_transactions, "2026"),
            (&with_transactions, "2026-02"),
            (&with_transactions, "2019"),
        ] {
            assert!(table(pool, date).await.accounts.is_empty(), "{date}");
        }
    }

    #[tokio::test]
    async fn respects_the_role_of_the_viewer() {
        let pool = pool(TRANSACTIONS).await;
        for (viewer_id, role, expected) in [
            (1, Role::Manager, vec!["Card", "Cash", "Second"]),
            (1, Role::Member, vec!["Card", "Cash"]),
            (2, Role::Member, vec!["Second"]),
            (2, Role::Assistant, vec!["Cash", "Second"]),
        ] {
            let table = MonthlyTable::load(
                &pool,
                1,
                viewer_id,
                role,
                TransactionType::Expense,
                DateType::Processed,
                Some("2026"),
            )
            .await
            .unwrap();
            let names: Vec<_> = table.accounts.iter().map(|a| a.name.as_str()).collect();
            assert_eq!(names, expected);
        }
    }

    #[tokio::test]
    async fn sums_income_for_accounts_that_have_any() {
        let table = MonthlyTable::load(
            &pool(TRANSACTIONS).await,
            1,
            1,
            Role::Manager,
            TransactionType::Income,
            DateType::Processed,
            Some("2026-02..2026-03"),
        )
        .await
        .unwrap();
        assert_eq!(columns(&table), [("Cash", 9000.0, 4500.0)]);
        assert_eq!(
            rows(&table),
            [
                ("2026-03", "2026-03", vec![9000.0]),
                ("2026-02", "2026-02", vec![0.0]),
            ]
        );
    }

    #[tokio::test]
    async fn billed_transactions_are_summed_by_billing_month() {
        let pool = pool(TRANSACTIONS).await;
        let load = |transaction_type, date| {
            MonthlyTable::load(
                &pool,
                1,
                1,
                Role::Manager,
                transaction_type,
                DateType::Billed,
                date,
            )
        };
        // Nothing is billed yet, and there is no fallback to the transaction date.
        let table = load(TransactionType::Expense, None).await.unwrap();
        assert!(table.accounts.is_empty() && table.months.is_empty());

        bill(&pool).await;
        let months = MonthlyTable::available_months(&pool, 1, 1, Role::Manager, DateType::Billed)
            .await
            .unwrap();
        assert_eq!(months, ["2026-03", "2026-04", "2026-05", "2026-06"]);

        let table = load(TransactionType::Expense, Some("2026")).await.unwrap();
        assert_eq!(
            columns(&table),
            [("Card", 100.0, 25.0), ("Cash", 35.0, 8.75)]
        );
        assert_eq!(
            rows(&table),
            [
                ("2026-06", "2026-06", vec![0.0, 5.0]),
                ("2026-05", "2026-05", vec![0.0, 0.0]),
                ("2026-04", "2026-04", vec![0.0, 0.0]),
                ("2026-03", "2026-03", vec![100.0, 30.0]),
            ]
        );
        let income = load(TransactionType::Income, Some("2026-06"))
            .await
            .unwrap();
        assert_eq!(columns(&income), [("Cash", 9000.0, 9000.0)]);
    }

    #[tokio::test]
    async fn counts_the_transactions_behind_each_amount() {
        let table = table(&pool(TRANSACTIONS).await, "2026-01..2026-03").await;
        let totals: Vec<_> = table.accounts.iter().map(|a| a.total.tooltip()).collect();
        assert_eq!(totals, ["2 transactions", "3 transactions"]);
        let january: Vec<_> = table.months[2]
            .amounts
            .iter()
            .map(|a| a.tooltip())
            .collect();
        assert_eq!(january, ["1 transaction", "2 transactions"]);
        assert_eq!(table.months[1].amounts[0].tooltip(), "0 transactions");
    }

    #[tokio::test]
    async fn links_open_matching_totals() {
        let pool = pool(TRANSACTIONS).await;
        bill(&pool).await;
        for (date_type, date) in [
            (DateType::Processed, "2026-01-15..2026-03-10"),
            (DateType::Billed, "2026-03-05..2026-06-20"),
        ] {
            for transaction_type in [TransactionType::Income, TransactionType::Expense] {
                let table = MonthlyTable::load(
                    &pool,
                    1,
                    1,
                    Role::Manager,
                    transaction_type,
                    date_type,
                    Some(date),
                )
                .await
                .unwrap();
                assert!(!table.accounts.is_empty());
                let mut links = Vec::new();
                for (index, account) in table.accounts.iter().enumerate() {
                    links.push((table.date.as_str(), account.name.as_str(), account.total));
                    for month in &table.months {
                        links.push((
                            month.date.as_str(),
                            account.name.as_str(),
                            month.amounts[index],
                        ));
                    }
                }
                for (date, account, amount) in links {
                    let filters = TransactionFilters {
                        date: Some(date),
                        date_type,
                        account: Some(account),
                        ..Default::default()
                    };
                    let report = Dashboard::report(&pool, 1, 1, Role::Manager, filters)
                        .await
                        .unwrap();
                    let total = match transaction_type {
                        TransactionType::Income => report.income,
                        TransactionType::Expense => report.expenses,
                    };
                    assert_eq!(total, amount.amount, "{date} {account}");
                    let page = Dashboard::transactions(&pool, 1, 1, Role::Manager, filters, 0, 60)
                        .await
                        .unwrap();
                    let count = page
                        .transactions
                        .iter()
                        .filter(|t| t.transaction_type == transaction_type.as_str())
                        .count();
                    assert_eq!(count as i64, amount.count, "{date} {account}");
                }
            }
        }
    }

    #[test]
    fn formats_refunds_with_a_minus_sign() {
        for (amount, expected) in [
            (1234.5, "1,234"),
            (-1234.0, "−1,234"),
            (0.0, "0"),
            (-0.2, "0"),
        ] {
            assert_eq!(MonthlyAmount { amount, count: 1 }.to_string(), expected);
        }
    }
}
