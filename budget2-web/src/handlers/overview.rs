use super::dashboard::DashboardQuery;
use crate::helpers::*;
use axum::extract::RawQuery;
use chrono::NaiveDate;
use model::TransactionType;
use serde::Deserialize;

/// Query-string state only used by the overview.
#[derive(Debug, Default, Deserialize)]
pub struct OverviewQuery {
    /// Shows income when `income`, otherwise expenses.
    #[serde(default, rename = "type")]
    transaction_type: String,
}

impl OverviewQuery {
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
    csrf_token: String,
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

    let months = model::MonthlyTable::available_months(
        &state.pool,
        membership.household_id,
        user.id,
        membership.role,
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
