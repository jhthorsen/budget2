use super::Pool;
use chrono::{Months, NaiveDate};

/// Which of the dates of a transaction to use.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DateType {
    /// The date the transaction was processed, which every transaction has.
    #[default]
    Processed,
    /// The date the transaction is billed. Transactions without one are left out.
    Billed,
}

impl DateType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Processed => "processed",
            Self::Billed => "billed",
        }
    }

    /// Column in the `transactions t` table.
    pub(super) fn column(self) -> &'static str {
        match self {
            Self::Processed => "t.processed_at",
            Self::Billed => "t.billed_at",
        }
    }
}

/// Aggregated dashboard data for one user and one set of transaction filters.
#[derive(Debug, Default)]
pub struct Dashboard {
    /// Sum of amounts for matching income transactions.
    pub income: f64,
    /// Sum of amounts for matching expense transactions.
    pub expenses: f64,
    /// Number of transactions matching the supplied filters.
    pub transaction_count: i64,
    /// Number of matching transactions whose category is unset.
    pub uncategorized_count: i64,
    /// Friendly account names available in the transaction filter for this user.
    pub transaction_filter_accounts: Vec<String>,
    /// Categories available in the transaction filter, including uncategorized when present.
    pub transaction_filter_categories: Vec<TransactionFilterOption>,
    /// Daily totals grouped by account or category and transaction type.
    pub line_points: Vec<LinePoint>,
}

impl Dashboard {
    pub fn formatted_income(&self) -> String {
        format_amount(self.income)
    }

    pub fn formatted_expenses(&self) -> String {
        format_amount(self.expenses)
    }
}

/// A transaction row prepared for display in the dashboard table.
#[derive(Debug, sqlx::FromRow)]
pub struct Transaction {
    /// Database identifier used when editing the transaction.
    pub id: i64,
    /// Date on which the transaction was processed.
    pub processed_at: String,
    /// Date on which the transaction is billed, if known; only set by imports.
    pub billed_at: Option<String>,
    /// Account the transaction belongs to.
    pub account_id: i64,
    /// Original transaction description.
    pub description: String,
    /// Friendly account name, falling back to the account name; used by the dashboard filter link.
    pub account_name: String,
    /// Category identifier used by the dashboard filter link; zero means uncategorized.
    pub category_id: i64,
    /// Category name, or “Uncategorized” when no category is assigned.
    pub category_name: String,
    /// Transaction kind, currently `income` or `expense`.
    pub transaction_type: String,
    /// Amount in the account’s currency.
    pub amount: f64,
}

impl Transaction {
    pub fn formatted_amount(&self) -> String {
        format_amount(self.amount)
    }

    pub async fn load_for_edit(
        pool: &Pool,
        id: i64,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
    ) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as::<_, Self>(
            r#"select t.id, t.processed_at, t.billed_at, t.account_id, t.description,
              coalesce(nullif(a.friendly, ''), a.name) as account_name,
              coalesce(t.category_id, 0) as category_id,
              coalesce(c.name, 'Uncategorized') as category_name,
              t.type as transaction_type, t.amount
            from transactions t join accounts a on a.id = t.account_id
            left join categories c on c.id = t.category_id
            where t.id = ? and a.household_id = ? and (? = 'manager' or t.user_id = ?)"#,
        )
        .bind(id)
        .bind(household_id)
        .bind(role.as_str())
        .bind(viewer_id)
        .fetch_optional(pool)
        .await
    }

    pub async fn save(
        &self,
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
    ) -> Result<(), sqlx::Error> {
        if !matches!(self.transaction_type.as_str(), "income" | "expense")
            || self.amount < 0.0
            || self.description.trim().is_empty()
            || chrono::NaiveDate::parse_from_str(&self.processed_at, "%Y-%m-%d").is_err()
        {
            return super::invalid("Invalid transaction.");
        }
        let updated = sqlx::query(
            r#"update transactions set account_id = ?, category_id = nullif(?, 0), type = ?, amount = ?, description = ?, processed_at = ?
            where id = ? and (? = 'manager' or user_id = ?)
              and exists (select 1 from accounts where id = ? and household_id = ?)
              and (? = 0 or exists (select 1 from categories where id = ? and household_id = ?))"#,
        )
        .bind(self.account_id)
        .bind(self.category_id)
        .bind(&self.transaction_type)
        .bind(self.amount)
        .bind(self.description.trim())
        .bind(&self.processed_at)
        .bind(self.id)
        .bind(role.as_str())
        .bind(viewer_id)
        .bind(self.account_id)
        .bind(household_id)
        .bind(self.category_id)
        .bind(self.category_id)
        .bind(household_id)
        .execute(pool)
        .await?;
        if updated.rows_affected() == 0 {
            return super::invalid("Transaction was not found or cannot be edited.");
        }
        Ok(())
    }
}

/// One page of dashboard transactions and its pagination state.
#[derive(Debug)]
pub struct Transactions {
    /// Transactions returned for the requested page.
    pub transactions: Vec<Transaction>,
    /// True when the query found at least one additional transaction.
    pub has_more: bool,
}

/// A category choice for a transaction filter.
#[derive(Debug, sqlx::FromRow)]
pub struct TransactionFilterOption {
    /// Database identifier submitted when this option is selected.
    pub id: i64,
    /// Label shown in the filter dropdown.
    pub name: String,
}

/// One aggregated value sent to the dashboard’s daily movement chart.
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct LinePoint {
    /// Calendar day represented by this aggregate.
    pub day: String,
    /// Chart series name: account when unfiltered by account, otherwise category.
    pub series: String,
    /// Aggregate amount for this day, series, and transaction type.
    pub amount: f64,
    /// Transaction kind used to draw the income or expense line.
    pub transaction_type: String,
    /// Distinct source currencies found in the grouped transactions; currently not displayed by the dashboard.
    pub original_currency: String,
}

/// Optional criteria applied to dashboard totals, chart data, and table rows.
#[derive(Debug, Default, Clone, Copy)]
pub struct TransactionFilters<'a> {
    /// Date to filter, chart and order by.
    pub date_type: DateType,
    /// Optional prefix of the date, or an inclusive range such as `2026-01..2026-03`.
    pub date: Option<&'a str>,
    /// Optional case-insensitive substring matched against `description`.
    pub description: Option<&'a str>,
    /// Optional friendly account name, or the account name for accounts without one.
    pub account: Option<&'a str>,
    /// Optional category identifier; `0` means no category.
    pub category_id: Option<i64>,
    /// Optional inclusive lower bound for `amount`.
    pub minimum_amount: Option<f64>,
}

/// Calendar bounds described by a date filter; an absent bound is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateFilter {
    /// First matching day.
    pub(super) start: Option<NaiveDate>,
    /// Day after the last matching day.
    pub(super) end: Option<NaiveDate>,
}

impl DateFilter {
    /// Parses a year, month, day, or two of those separated by `..`, where either side can be empty.
    pub fn parse(text: &str) -> Option<Self> {
        let Some((left, right)) = text.split_once("..") else {
            let (start, end) = date_period(text.trim())?;
            return Some(Self {
                start: Some(start),
                end: Some(end),
            });
        };
        let side = |text: &str| match text.trim() {
            "" => Some(None),
            text => date_period(text).map(Some),
        };
        let (mut left, mut right) = (side(left)?, side(right)?);
        if let (Some((left_start, _)), Some((_, right_end))) = (left, right) {
            if left_start >= right_end {
                std::mem::swap(&mut left, &mut right);
            }
        }
        Some(Self {
            start: left.map(|(start, _)| start),
            end: right.map(|(_, end)| end),
        })
    }

    /// First matching day, if limited.
    pub fn from(&self) -> Option<NaiveDate> {
        self.start
    }

    /// Last matching day, if limited.
    pub fn to(&self) -> Option<NaiveDate> {
        self.end.and_then(|end| end.pred_opt())
    }
}

/// Returns the first day of a year, month, or day, and the day after its last.
pub(super) fn date_period(text: &str) -> Option<(NaiveDate, NaiveDate)> {
    let (date, months) = match text.len() {
        4 => (format!("{text}-01-01"), 12),
        7 => (format!("{text}-01"), 1),
        10 => (text.to_owned(), 0),
        _ => return None,
    };
    let start = NaiveDate::parse_from_str(&date, "%Y-%m-%d").ok()?;
    let end = if months == 0 {
        start.succ_opt()?
    } else {
        start.checked_add_months(Months::new(months))?
    };
    Some((start, end))
}

/// Splits a date filter into SQL values: a prefix, an inclusive start, and an exclusive end.
/// Anything that is not a valid range is matched as a prefix.
fn date_conditions(date: Option<&str>) -> (Option<&str>, Option<String>, Option<String>) {
    match date
        .filter(|date| date.contains(".."))
        .and_then(DateFilter::parse)
    {
        Some(range) => (
            None,
            range.start.map(|date| date.to_string()),
            range.end.map(|date| date.to_string()),
        ),
        None => (date, None, None),
    }
}

impl Dashboard {
    pub async fn report(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
        filters: TransactionFilters<'_>,
    ) -> Result<Self, sqlx::Error> {
        let date_column = filters.date_type.column();
        let (_, report_month) =
            report_months(pool, household_id, viewer_id, role, filters.date_type).await?;

        let (transaction_filter_accounts, transaction_filter_categories) =
            Self::transaction_filter_options(pool, household_id, viewer_id, role).await?;
        let line_points =
            Self::daily_line_points(pool, household_id, viewer_id, role, &report_month, filters)
                .await?;
        let (date_prefix, date_start, date_end) = date_conditions(filters.date);
        let (income, expenses, transaction_count, uncategorized_count) =
            sqlx::query_as::<_, (f64, f64, i64, i64)>(
            &format!(r#"select
              coalesce(sum(case when t.type = 'income' then t.amount else 0.0 end), 0.0) as income,
              coalesce(sum(case when t.type = 'expense' then t.amount else 0.0 end), 0.0) as expenses,
              count(*) as transaction_count,
              coalesce(sum(case when t.category_id is null then 1 else 0 end), 0) as uncategorized_count
            from transactions t join accounts a on a.id = t.account_id
            where a.household_id = ?
              and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))
              and {date_column} is not null
              and (? is null or {date_column} like ? || '%')
              and (? is null or {date_column} >= ?)
              and (? is null or {date_column} < ?)
              and (? is null or instr(lower(t.description), lower(?)) > 0)
              and (? is null or coalesce(nullif(a.friendly, ''), a.name) = ?)
              and (? is null or (? = 0 and t.category_id is null) or t.category_id = ?)
              and (? is null or t.amount >= ?)"#),
        )
            .bind(household_id)
            .bind(role.as_str())
            .bind(role.as_str())
            .bind(viewer_id)
            .bind(role.as_str())
            .bind(viewer_id)
            .bind(date_prefix)
            .bind(date_prefix)
            .bind(&date_start)
            .bind(&date_start)
            .bind(&date_end)
            .bind(&date_end)
            .bind(filters.description)
            .bind(filters.description)
            .bind(filters.account)
            .bind(filters.account)
            .bind(filters.category_id)
            .bind(filters.category_id)
            .bind(filters.category_id)
            .bind(filters.minimum_amount)
            .bind(filters.minimum_amount)
            .fetch_one(pool)
            .await?;

        Ok(Self {
            income,
            expenses,
            transaction_count,
            uncategorized_count,
            transaction_filter_accounts,
            transaction_filter_categories,
            line_points,
        })
    }

    pub(super) async fn transaction_filter_options(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
    ) -> Result<(Vec<String>, Vec<TransactionFilterOption>), sqlx::Error> {
        let accounts = sqlx::query_scalar::<_, String>(
            r#"select distinct coalesce(nullif(friendly, ''), name) as label
            from accounts where household_id = ? and (? != 'member' or user_id = ?)
            order by label"#,
        )
        .bind(household_id)
        .bind(role.as_str())
        .bind(viewer_id)
        .fetch_all(pool)
        .await?;
        let categories = sqlx::query_as::<_, TransactionFilterOption>(
            r#"select distinct c.id, c.name from categories c
            join transactions t on t.category_id = c.id join accounts a on a.id = t.account_id
            where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))
            union all select 0 as id, 'Uncategorized' as name
            where exists (select 1 from transactions t join accounts a on a.id = t.account_id
                where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?)) and t.category_id is null)
            order by name"#,
        )
        .bind(household_id).bind(role.as_str()).bind(role.as_str()).bind(viewer_id).bind(role.as_str()).bind(viewer_id)
        .bind(household_id).bind(role.as_str()).bind(role.as_str()).bind(viewer_id).bind(role.as_str()).bind(viewer_id)
        .fetch_all(pool)
        .await?;
        Ok((accounts, categories))
    }

    async fn daily_line_points(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
        report_month: &str,
        filters: TransactionFilters<'_>,
    ) -> Result<Vec<LinePoint>, sqlx::Error> {
        let (start, end) = chart_interval(report_month, filters.date);
        let date_column = filters.date_type.column();
        if let Some(account) = filters.account {
            sqlx::query_as::<_, LinePoint>(
                &format!(r#"select {date_column} as day, coalesce(c.name, 'Uncategorized') as series,
                t.type as transaction_type, coalesce(group_concat(distinct nullif(trim(t.original_currency), '')), '') as original_currency,
                sum(t.amount) as amount from transactions t left join categories c on c.id = t.category_id
                join accounts a on a.id = t.account_id
                where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))
                and coalesce(nullif(a.friendly, ''), a.name) = ?
                and {date_column} >= ? and {date_column} < ?
                group by {date_column}, t.category_id, t.type order by day, series, transaction_type"#),
            )
            .bind(household_id).bind(role.as_str()).bind(role.as_str()).bind(viewer_id).bind(role.as_str()).bind(viewer_id).bind(account).bind(&start).bind(&end)
            .fetch_all(pool).await
        } else {
            sqlx::query_as::<_, LinePoint>(
                &format!(r#"select {date_column} as day, coalesce(nullif(a.friendly, ''), a.name) as series,
                t.type as transaction_type, coalesce(group_concat(distinct nullif(trim(t.original_currency), '')), '') as original_currency,
                sum(t.amount) as amount from transactions t join accounts a on a.id = t.account_id
                where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?)) and {date_column} >= ? and {date_column} < ?
                group by {date_column}, coalesce(nullif(a.friendly, ''), a.name), t.type order by day, series, transaction_type"#),
            )
            .bind(household_id).bind(role.as_str()).bind(role.as_str()).bind(viewer_id).bind(role.as_str()).bind(viewer_id).bind(&start).bind(&end)
            .fetch_all(pool).await
        }
    }

    pub async fn transactions(
        pool: &Pool,
        household_id: i64,
        viewer_id: i64,
        role: super::Role,
        filters: TransactionFilters<'_>,
        offset: i64,
        limit: i64,
    ) -> Result<Transactions, sqlx::Error> {
        let (date_prefix, date_start, date_end) = date_conditions(filters.date);
        let date_column = filters.date_type.column();
        let mut transactions = sqlx::query_as::<_, Transaction>(&format!(
            r#"select
              t.id,
              t.processed_at,
              t.billed_at,
              t.account_id,
              t.description,
              coalesce(nullif(a.friendly, ''), a.name) as account_name,
              coalesce(t.category_id, 0) as category_id,
              coalesce(c.name, 'Uncategorized') as category_name,
              t.type as transaction_type,
              t.amount
            from transactions t
            join accounts a on a.id = t.account_id
            left join categories c on c.id = t.category_id
            where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))
              and {date_column} is not null
              and (? is null or {date_column} like ? || '%')
              and (? is null or {date_column} >= ?)
              and (? is null or {date_column} < ?)
              and (? is null or instr(lower(t.description), lower(?)) > 0)
              and (? is null or coalesce(nullif(a.friendly, ''), a.name) = ?)
              and (? is null or (? = 0 and t.category_id is null) or t.category_id = ?)
              and (? is null or t.amount >= ?)
            order by {date_column} desc, t.id desc
            limit ? offset ?"#,
        ))
        .bind(household_id)
        .bind(role.as_str())
        .bind(role.as_str())
        .bind(viewer_id)
        .bind(role.as_str())
        .bind(viewer_id)
        .bind(date_prefix)
        .bind(date_prefix)
        .bind(&date_start)
        .bind(&date_start)
        .bind(&date_end)
        .bind(&date_end)
        .bind(filters.description)
        .bind(filters.description)
        .bind(filters.account)
        .bind(filters.account)
        .bind(filters.category_id)
        .bind(filters.category_id)
        .bind(filters.category_id)
        .bind(filters.minimum_amount)
        .bind(filters.minimum_amount)
        .bind(limit + 1)
        .bind(offset)
        .fetch_all(pool)
        .await?;
        let has_more = transactions.len() as i64 > limit;
        if has_more {
            transactions.pop();
        }
        Ok(Transactions {
            transactions,
            has_more,
        })
    }
}

/// First and last month with transactions by the given date, or empty strings when there are none.
pub(super) async fn report_months(
    pool: &Pool,
    household_id: i64,
    viewer_id: i64,
    role: super::Role,
    date_type: DateType,
) -> Result<(String, String), sqlx::Error> {
    let date_column = date_type.column();
    sqlx::query_as::<_, (String, String)>(&format!(
        "select coalesce(min(substr({date_column}, 1, 7)), ''), coalesce(max(substr({date_column}, 1, 7)), '') from transactions t join accounts a on a.id = t.account_id where a.household_id = ? and (? = 'manager' or (? = 'assistant' and t.imported_by_user_id = ?) or (? = 'member' and a.user_id = ?))",
    ))
    .bind(household_id).bind(role.as_str()).bind(role.as_str()).bind(viewer_id).bind(role.as_str()).bind(viewer_id)
    .fetch_one(pool)
    .await
}

fn chart_interval(report_month: &str, date_filter: Option<&str>) -> (String, String) {
    let month_start =
        |month: &str| NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").ok();
    if let Some((date, filter)) =
        date_filter.and_then(|date| Some((date, DateFilter::parse(date)?)))
    {
        // A single day is shown with the preceding year for context.
        let start = if date.len() == 10 && !date.contains("..") {
            filter
                .start
                .and_then(|day| day.checked_sub_months(Months::new(12)))
        } else {
            filter.start
        };
        return (
            start.map(|day| day.to_string()).unwrap_or_default(),
            filter
                .end
                .map_or_else(|| "9999-12-31".to_owned(), |day| day.to_string()),
        );
    }
    if let Some(start) = month_start(report_month) {
        if let (Some(from), Some(to)) = (
            start.checked_sub_months(Months::new(11)),
            start.checked_add_months(Months::new(1)),
        ) {
            return (from.to_string(), to.to_string());
        }
    }
    (String::new(), String::new())
}

pub(super) fn format_amount(amount: f64) -> String {
    let amount = format!("{:.0}", amount.abs());
    let mut formatted = String::with_capacity(amount.len() + amount.len() / 3);
    for (index, character) in amount.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted.chars().rev().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_transaction_owner_or_manager_can_save() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'one@example.com', 'One', 'test', 'one'), (2, 'two@example.com', 'Two', 'test', 'two'), (3, 'three@example.com', 'Three', 'test', 'three')",
            "insert into households (id, name) values (1, 'Family')",
            "insert into accounts (id, user_id, household_id, name) values (1, 1, 1, 'Checking')",
            "insert into transactions (id, user_id, account_id, type, amount, original_amount, description, processed_at, billed_at) values (1, 1, 1, 'expense', 10, 10, 'Owned', '2026-01-01', '2026-02-10'), (2, 2, 1, 'expense', 20, 20, 'Other', '2026-01-01', null)",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        let transaction = |id: i64, description: &str| Transaction {
            id,
            account_id: 1,
            category_id: 0,
            transaction_type: "expense".into(),
            amount: 10.0,
            description: description.into(),
            processed_at: "2026-01-02".into(),
            billed_at: None,
            account_name: String::new(),
            category_name: String::new(),
        };
        transaction(1, "Updated")
            .save(&pool, 1, 1, crate::Role::Member)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("select description from transactions where id = 1")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "Updated"
        );
        // The billing date cannot be edited, so it has to survive.
        let saved = Transaction::load_for_edit(&pool, 1, 1, 1, crate::Role::Member)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.processed_at, "2026-01-02");
        assert_eq!(saved.billed_at.as_deref(), Some("2026-02-10"));
        assert!(
            transaction(2, "Denied")
                .save(&pool, 1, 1, crate::Role::Assistant)
                .await
                .is_err()
        );
        transaction(2, "Manager update")
            .save(&pool, 1, 3, crate::Role::Manager)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn chart_currencies_are_optional_and_aggregated_in_both_views() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'chart@example.com', 'Chart', 'test', 'chart')",
            "insert into households (id, name) values (1, 'Family')",
            "insert into accounts (id, user_id, household_id, name) values (1, 1, 1, 'Checking')",
            "insert into categories (id, household_id, name) values (1, 1, 'Travel')",
            "insert into transactions (user_id, account_id, category_id, type, amount, original_amount, original_currency, description, processed_at) values
             (1, 1, 1, 'expense', 12.34, 10, 'USD', 'A', '2026-01-01'),
             (1, 1, 1, 'expense', 10, 10, 'USD', 'B', '2026-01-01'),
             (1, 1, 1, 'income', 5, 5, 'EUR', 'C', '2026-01-01'),
             (1, 1, 1, 'expense', 1, 1, '', 'D', '2026-01-02')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        for account in [None, Some("Checking")] {
            let report = Dashboard::report(
                &pool,
                1,
                1,
                crate::Role::Manager,
                TransactionFilters {
                    account,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(report.line_points.len(), 3);
            assert!((report.line_points[0].amount - 22.34).abs() < 0.00001);
            assert_eq!(report.line_points[0].transaction_type, "expense");
            assert_eq!(report.line_points[0].original_currency, "USD");
            assert_eq!(report.line_points[1].amount, 5.0);
            assert_eq!(report.line_points[1].transaction_type, "income");
            assert_eq!(report.line_points[1].original_currency, "EUR");
            assert!(report.line_points[2].original_currency.is_empty());
        }
    }

    #[tokio::test]
    async fn groups_accounts_with_the_same_friendly_name() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'group@example.com', 'Group', 'test', 'group')",
            "insert into households (id, name) values (1, 'Family')",
            "insert into accounts (id, user_id, household_id, name, friendly) values (1, 1, 1, 'Checking-1', 'Checking'), (2, 1, 1, 'Checking-2', 'Checking')",
            "insert into transactions (user_id, account_id, type, amount, original_amount, description, processed_at) values (1, 1, 'expense', 10, 10, 'One', '2026-01-01'), (1, 2, 'expense', 20, 20, 'Two', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        let filters = TransactionFilters {
            account: Some("Checking"),
            ..Default::default()
        };
        let report = Dashboard::report(&pool, 1, 1, crate::Role::Manager, filters)
            .await
            .unwrap();
        assert_eq!(report.transaction_filter_accounts, ["Checking"]);
        assert_eq!(report.transaction_count, 2);
        assert_eq!(report.expenses, 30.0);
        assert_eq!(report.line_points.len(), 1);
        assert_eq!(report.line_points[0].amount, 30.0);

        let transactions =
            Dashboard::transactions(&pool, 1, 1, crate::Role::Manager, filters, 0, 60)
                .await
                .unwrap();
        assert_eq!(transactions.transactions.len(), 2);

        // Neither an id nor the name hidden behind a friendly name matches.
        for account in ["1", "Checking-1"] {
            let filters = TransactionFilters {
                account: Some(account),
                ..Default::default()
            };
            let report = Dashboard::report(&pool, 1, 1, crate::Role::Manager, filters)
                .await
                .unwrap();
            assert_eq!(report.transaction_count, 0, "{account}");
        }
    }

    #[tokio::test]
    async fn billing_date_leaves_out_transactions_without_one() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'bill@example.com', 'Bill', 'test', 'bill')",
            "insert into households (id, name) values (1, 'Family')",
            "insert into accounts (id, user_id, household_id, name) values (1, 1, 1, 'Card')",
            "insert into transactions (user_id, account_id, type, amount, original_amount, description, processed_at, billed_at) values
             (1, 1, 'expense', 1, 1, 'Late', '2025-12-03', '2026-02-10'),
             (1, 1, 'expense', 2, 2, 'Early', '2025-12-04', '2026-01-10'),
             (1, 1, 'expense', 4, 4, 'Unbilled', '2025-12-05', null)",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        let (processed, billed) = (DateType::Processed, DateType::Billed);
        for account in [None, Some("Card")] {
            for (date_type, date, descriptions, expenses, days) in [
                (
                    processed,
                    None,
                    vec!["Unbilled", "Early", "Late"],
                    7.0,
                    vec!["2025-12-03", "2025-12-04", "2025-12-05"],
                ),
                (
                    billed,
                    None,
                    vec!["Late", "Early"],
                    3.0,
                    vec!["2026-01-10", "2026-02-10"],
                ),
                (
                    billed,
                    Some(".."),
                    vec!["Late", "Early"],
                    3.0,
                    vec!["2026-01-10", "2026-02-10"],
                ),
                (
                    billed,
                    Some("2026-01"),
                    vec!["Early"],
                    2.0,
                    vec!["2026-01-10"],
                ),
                (billed, Some("2025-12"), vec![], 0.0, vec![]),
            ] {
                let filters = TransactionFilters {
                    account,
                    date,
                    date_type,
                    ..Default::default()
                };
                let report = Dashboard::report(&pool, 1, 1, crate::Role::Manager, filters)
                    .await
                    .unwrap();
                assert_eq!(report.expenses, expenses, "{filters:?}");
                assert_eq!(report.transaction_count, descriptions.len() as i64);
                let points: Vec<_> = report.line_points.iter().map(|p| p.day.as_str()).collect();
                assert_eq!(points, days, "{filters:?}");
                let page =
                    Dashboard::transactions(&pool, 1, 1, crate::Role::Manager, filters, 0, 60)
                        .await
                        .unwrap();
                let rows: Vec<_> = page
                    .transactions
                    .iter()
                    .map(|t| t.description.as_str())
                    .collect();
                assert_eq!(rows, descriptions, "{filters:?}");
            }
        }
    }

    #[test]
    fn parses_date_filters() {
        for (text, from, to) in [
            ("2026", "2026-01-01", "2026-12-31"),
            ("2024-02", "2024-02-01", "2024-02-29"),
            ("2026-03-10", "2026-03-10", "2026-03-10"),
            ("2026-01..2026-03", "2026-01-01", "2026-03-31"),
            ("2026-01-15 .. 2026-03-10", "2026-01-15", "2026-03-10"),
            ("2026-03..2026", "2026-03-01", "2026-12-31"),
            ("2026-03-10..2026-01-15", "2026-01-15", "2026-03-10"),
            ("2026-02..2026-01", "2026-01-01", "2026-02-28"),
            ("2026-01-15..", "2026-01-15", ""),
            ("..2026-03", "", "2026-03-31"),
            ("..", "", ""),
        ] {
            let filter = DateFilter::parse(text).unwrap_or_else(|| panic!("{text}"));
            let display = |date: Option<NaiveDate>| date.map(|d| d.to_string()).unwrap_or_default();
            assert_eq!(display(filter.from()), from, "{text}");
            assert_eq!(display(filter.to()), to, "{text}");
        }
        for text in [
            "",
            "2026-1",
            "2026-02-30",
            "2026-01..abc",
            "2026..2027..2028",
        ] {
            assert_eq!(DateFilter::parse(text), None, "{text}");
        }
    }

    #[test]
    fn chart_interval_follows_the_date_filter() {
        for (date, start, end) in [
            (Some("2026-01-15..2026-03-10"), "2026-01-15", "2026-03-11"),
            (Some("2026-01-15.."), "2026-01-15", "9999-12-31"),
            (Some("..2026-03"), "", "2026-04-01"),
            (Some("2025"), "2025-01-01", "2026-01-01"),
            (Some("2026-03"), "2026-03-01", "2026-04-01"),
            (Some("2026-03-10"), "2025-03-10", "2026-03-11"),
            (Some("invalid"), "2025-07-01", "2026-07-01"),
            (None, "2025-07-01", "2026-07-01"),
        ] {
            assert_eq!(
                chart_interval("2026-06", date),
                (start.to_owned(), end.to_owned()),
                "{date:?}"
            );
        }
    }

    #[tokio::test]
    async fn date_ranges_include_both_ends() {
        let pool = crate::build_pool("sqlite::memory:", true).await.unwrap();
        for statement in [
            "insert into users (id, email, name, oauth_provider, oauth_id) values (1, 'range@example.com', 'Range', 'test', 'range')",
            "insert into households (id, name) values (1, 'Family')",
            "insert into accounts (id, user_id, household_id, name) values (1, 1, 1, 'Checking')",
            "insert into transactions (user_id, account_id, type, amount, original_amount, description, processed_at) values
             (1, 1, 'expense', 1, 1, 'A', '2026-01-14'),
             (1, 1, 'expense', 2, 2, 'B', '2026-01-15'),
             (1, 1, 'expense', 4, 4, 'C', '2026-03-10'),
             (1, 1, 'expense', 8, 8, 'D', '2026-03-11')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        for (date, expenses, count) in [
            ("2026-01-15..2026-03-10", 6.0, 2),
            ("2026-01-15..", 14.0, 3),
            ("..2026-03-10", 7.0, 3),
            ("2026-03", 12.0, 2),
            ("2026-0", 15.0, 4),
            ("2026-01..abc", 0.0, 0),
        ] {
            let filters = TransactionFilters {
                date: Some(date),
                ..Default::default()
            };
            let report = Dashboard::report(&pool, 1, 1, crate::Role::Manager, filters)
                .await
                .unwrap();
            assert_eq!(report.expenses, expenses, "{date}");
            assert_eq!(report.transaction_count, count, "{date}");
            let page = Dashboard::transactions(&pool, 1, 1, crate::Role::Manager, filters, 0, 60)
                .await
                .unwrap();
            assert_eq!(page.transactions.len() as i64, count, "{date}");
        }
    }
}
