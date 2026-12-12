use super::dashboard::DashboardQuery;
use crate::helpers::*;
use axum::extract::RawQuery;
use chrono::NaiveDate;
use model::{DateType, TransactionType};
use serde::Deserialize;

/// Query-string state only used by the overview.
#[derive(Debug, Default, Deserialize)]
pub struct OverviewQuery {
    /// Shows income when `income`, otherwise expenses.
    #[serde(default, rename = "type")]
    transaction_type: String,
    /// Sums by transaction date when `processed`, otherwise by billing date.
    #[serde(default)]
    date_type: String,
}

impl OverviewQuery {
    fn date_type(&self) -> DateType {
        if self.date_type == DateType::Processed.as_str() {
            DateType::Processed
        } else {
            DateType::Billed
        }
    }

    fn transaction_type(&self) -> TransactionType {
        if self.transaction_type == TransactionType::Income.as_str() {
            TransactionType::Income
        } else {
            TransactionType::Expense
        }
    }
}

/// First and last selected month, limited to the available months.
/// Without a date filter, that is from January until the current month.
fn month_range(date: &str, months: &[String], today: NaiveDate) -> Option<(String, String)> {
    let (first, last) = (months.first()?, months.last()?);
    let available = |date: NaiveDate| {
        date.format("%Y-%m")
            .to_string()
            .clamp(first.clone(), last.clone())
    };
    if let Some(filter) = model::DateFilter::parse(date.trim()) {
        return Some((
            filter.from().map_or_else(|| first.clone(), available),
            filter.to().map_or_else(|| last.clone(), available),
        ));
    }
    let to = available(today);
    let from = format!("{}-01", &to[..4]).max(first.clone());
    Some((from, to))
}

/// Values rendered into the table with income or expenses per account and month.
#[derive(Template)]
#[template(path = "overview/index.html")]
struct OverviewTemplate {
    ctx: RequestContext,
    user: model::User,
    months: Vec<String>,
    month_from: String,
    month_to: String,
    table: model::MonthlyTable,
    is_income: bool,
    date_type: DateType,
    /// The requested date filter, kept when switching between the date types.
    date: String,
    csrf_token: String,
}

impl OverviewTemplate {
    fn title(&self) -> &'static str {
        self.title_for(&self.date_type)
    }

    fn title_for(&self, date_type: &DateType) -> &'static str {
        match (self.is_income, date_type) {
            (false, DateType::Billed) => "Billed by account",
            (false, DateType::Processed) => "Spending by account",
            (true, DateType::Billed) => "Billed income by account",
            (true, DateType::Processed) => "Income by account",
        }
    }
}

pub async fn get(
    State(state): State<AppState>,
    ctx: RequestContext,
    session: tower_sessions::Session,
    RawQuery(raw_query): RawQuery,
    Query(query): Query<DashboardQuery>,
    Query(overview): Query<OverviewQuery>,
) -> HttpResult {
    // The transactions used to be listed here, so keep old bookmarks working.
    if query.has_transaction_filters() {
        let url = format!("/transactions?{}", raw_query.unwrap_or_default());
        return Ok(axum::response::Redirect::to(&url).into_response());
    }
    let Ok((user, membership)) = get_current_membership(&state.pool, &session).await else {
        return Ok(axum::response::Redirect::to("/auth/login").into_response());
    };

    let date_type = overview.date_type();
    let months = model::MonthlyTable::available_months(
        &state.pool,
        membership.household_id,
        user.id,
        membership.role,
        date_type,
    )
    .await?;
    let today = chrono::Local::now().date_naive();
    let (month_from, month_to) = month_range(&query.date, &months, today).unwrap_or_default();
    let date = format!("{month_from}..{month_to}");
    let transaction_type = overview.transaction_type();
    let table = model::MonthlyTable::load(
        &state.pool,
        membership.household_id,
        user.id,
        membership.role,
        transaction_type,
        date_type,
        Some(&date),
    )
    .await?;
    let page = OverviewTemplate {
        ctx,
        user,
        months,
        month_from,
        month_to,
        table,
        is_income: transaction_type == TransactionType::Income,
        date_type,
        date: query.date.trim().to_owned(),
        csrf_token: csrf_token(&session).await?,
    };
    Ok(Html(page.render()?).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_available_months() {
        let months = ["2024-11", "2024-12", "2025-01", "2025-02", "2025-03"].map(String::from);
        for (date, today, from, to) in [
            ("", "2025-02-12", "2025-01", "2025-02"),
            ("", "2026-12-12", "2025-01", "2025-03"),
            ("", "2024-12-31", "2024-11", "2024-12"),
            ("invalid", "2025-02-12", "2025-01", "2025-02"),
            ("2025-01", "2025-02-12", "2025-01", "2025-01"),
            ("2024-12-15..2025-02-10", "2025-02-12", "2024-12", "2025-02"),
            ("2020..2030", "2025-02-12", "2024-11", "2025-03"),
            ("2025-01..", "2025-02-12", "2025-01", "2025-03"),
        ] {
            assert_eq!(
                month_range(date, &months, today.parse().unwrap()),
                Some((from.to_owned(), to.to_owned())),
                "{date} {today}"
            );
        }
        assert_eq!(month_range("", &[], "2025-02-12".parse().unwrap()), None);
    }

    #[test]
    fn shows_billed_unless_the_transaction_date_is_requested() {
        for (url, expected) in [
            ("/dashboard", DateType::Billed),
            ("/dashboard?date_type=billed", DateType::Billed),
            ("/dashboard?date_type=unknown", DateType::Billed),
            ("/dashboard?date_type=processed", DateType::Processed),
        ] {
            let query = Query::<OverviewQuery>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(query.date_type(), expected, "{url}");
        }
    }

    #[test]
    fn toggle_and_links_keep_the_mode() {
        let page = |date_type, table: model::MonthlyTable| {
            OverviewTemplate {
                ctx: RequestContext {
                    csr: true,
                    nonce: String::new(),
                    fluid: false,
                },
                user: model::User::default(),
                months: table
                    .months
                    .iter()
                    .map(|month| month.label.clone())
                    .collect(),
                month_from: "2026-01".into(),
                month_to: "2026-01".into(),
                table,
                is_income: true,
                date_type,
                date: "2026-01".into(),
                csrf_token: String::new(),
            }
            .render()
            .unwrap()
        };
        let toggles = ["billed", "processed"].map(|date_type| {
            format!("/dashboard?date_type={date_type}&amp;type=income&amp;date=2026-01")
        });

        let empty = page(DateType::Billed, model::MonthlyTable::default());
        assert!(empty.contains("No transactions have a billing date."));
        assert!(toggles.iter().all(|url| empty.contains(url)), "{empty}");

        for (date_type, title) in [
            (DateType::Billed, "Billed income by account</h1>"),
            (DateType::Processed, ">Income by account</h1>"),
        ] {
            let amount = model::MonthlyAmount {
                amount: 30.0,
                count: 2,
            };
            let html = page(
                date_type,
                model::MonthlyTable {
                    accounts: vec![model::MonthlyAccount {
                        name: "Card".into(),
                        total: amount,
                        average: 30.0,
                    }],
                    months: vec![model::MonthlyRow {
                        label: "2026-01".into(),
                        date: "2026-01".into(),
                        amounts: vec![amount],
                    }],
                    date: "2026-01".into(),
                },
            );
            assert!(html.contains(title), "{html}");
            assert!(toggles.iter().all(|url| html.contains(url)), "{html}");
            let mode = date_type.as_str();
            let link = format!("/transactions?date_type={mode}&amp;date=2026-01");
            assert_eq!(html.matches(&link).count(), 4, "{html}");
            let field = format!(r#"name="date_type" value="{mode}""#);
            assert!(html.contains(&field), "{html}");
            assert_eq!(html.matches(r#"data-tooltip="2 transactions""#).count(), 2);
        }
    }

    #[test]
    fn shows_expenses_unless_income_is_requested() {
        for (url, expected) in [
            ("/dashboard", TransactionType::Expense),
            ("/dashboard?type=expense", TransactionType::Expense),
            ("/dashboard?type=unknown", TransactionType::Expense),
            ("/dashboard?date=2026&type=income", TransactionType::Income),
        ] {
            let query = Query::<OverviewQuery>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(query.transaction_type(), expected, "{url}");
        }
    }
}
