use crate::helpers::*;
use serde::Deserialize;

const TRANSACTION_ROWS: i64 = 60;
const CHART_COLORS: [&str; 12] = [
    "#2f855a", "#3182ce", "#805ad5", "#d69e2e", "#d53f8c", "#dd6b20", "#319795", "#00a3c4",
    "#5a67d8", "#b83280", "#718096", "#c05621",
];

struct ChartSeries {
    name: String,
    color: &'static str,
    points: Vec<model::LinePoint>,
}

/// Groups expenses by series name; income is not charted.
fn chart_series(points: Vec<model::LinePoint>) -> Vec<ChartSeries> {
    let mut series = Vec::new();
    for point in points
        .into_iter()
        .filter(|point| point.transaction_type == "expense")
    {
        if let Some(index) = series
            .iter()
            .position(|item: &ChartSeries| item.name == point.series)
        {
            series[index].points.push(point);
        } else {
            series.push(ChartSeries {
                name: point.series.clone(),
                color: "",
                points: vec![point],
            });
        }
    }
    series.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    for (index, item) in series.iter_mut().enumerate() {
        item.color = CHART_COLORS[index % CHART_COLORS.len()];
    }
    series
}

/// Query-string state shared by the dashboard summary, chart, and transaction list.
#[derive(Debug, Default, Deserialize)]
pub struct DashboardQuery {
    /// A year, month (`YYYY-MM`) or day (`YYYY-MM-DD`), or a range of those such as `2026-01..2026-03`.
    #[serde(default)]
    pub(super) date: String,
    /// Filters on the billing date when `billed`, otherwise on the transaction date.
    #[serde(default)]
    date_type: String,
    /// Case-insensitive substring to find in the transaction description.
    #[serde(default)]
    description: String,
    /// Friendly account name from the account filter; an empty value means all accounts.
    #[serde(default)]
    account: String,
    /// Category selector from the category filter; `0` represents uncategorized transactions.
    #[serde(default)]
    category: String,
    /// Optional minimum transaction amount from the dashboard filter form.
    #[serde(default)]
    amount: String,
    /// Number of transactions to skip when loading the next page.
    #[serde(default)]
    offset: i64,
}

impl DashboardQuery {
    fn date_type(&self) -> model::DateType {
        if self.date_type == model::DateType::Billed.as_str() {
            model::DateType::Billed
        } else {
            model::DateType::Processed
        }
    }

    /// True when filtering on anything but the date.
    pub(super) fn has_transaction_filters(&self) -> bool {
        [
            &self.description,
            &self.account,
            &self.category,
            &self.amount,
        ]
        .iter()
        .any(|value| !value.trim().is_empty())
    }

    fn filters(&self) -> model::TransactionFilters<'_> {
        model::TransactionFilters {
            date: (!self.date.trim().is_empty()).then_some(self.date.trim()),
            date_type: self.date_type(),
            description: (!self.description.trim().is_empty()).then_some(self.description.trim()),
            account: (!self.account.trim().is_empty()).then_some(self.account.as_str()),
            category_id: self.category.parse().ok(),
            minimum_amount: self.amount.parse().ok(),
        }
    }

    /// First day of the date filter for the date picker, or empty when not limited.
    fn date_from(&self) -> String {
        model::DateFilter::parse(&self.date)
            .and_then(|filter| filter.from())
            .map(|date| date.to_string())
            .unwrap_or_default()
    }

    /// Last day of the date filter for the date picker, or empty when not limited.
    fn date_to(&self) -> String {
        model::DateFilter::parse(&self.date)
            .and_then(|filter| filter.to())
            .map(|date| date.to_string())
            .unwrap_or_default()
    }

    fn category_id(&self) -> i64 {
        self.category.parse().unwrap_or(-1)
    }
}

/// Values rendered into the full dashboard page.
#[derive(Template)]
#[template(path = "dashboard/index.html")]
pub struct DashboardTemplate {
    ctx: RequestContext,
    user: model::User,
    formatted_income: String,
    formatted_expenses: String,
    transaction_count: i64,
    uncategorized_count: i64,
    transaction_filter_accounts: Vec<String>,
    transaction_filter_categories: Vec<model::TransactionFilterOption>,
    filters: DashboardQuery,
    chart_series: Vec<ChartSeries>,
    csrf_token: String,
}

#[derive(Deserialize)]
pub struct TransactionForm {
    csrf_token: String,
    id: i64,
    account_id: i64,
    category_id: i64,
    transaction_type: String,
    amount: f64,
    description: String,
    processed_at: String,
}

impl From<TransactionForm> for model::Transaction {
    fn from(form: TransactionForm) -> Self {
        Self {
            id: form.id,
            account_id: form.account_id,
            category_id: form.category_id,
            transaction_type: form.transaction_type,
            amount: form.amount,
            description: form.description,
            processed_at: form.processed_at,
            // Only set by imports, so this is not saved.
            billed_at: None,
            account_name: String::new(),
            category_name: String::new(),
        }
    }
}

#[derive(Template)]
#[template(path = "dashboard/transaction_form.html")]
struct TransactionFormTemplate {
    transaction: model::Transaction,
    categories: Vec<model::Category>,
    csrf_token: String,
}

#[derive(Template)]
#[template(path = "dashboard/transaction_saved.html")]
struct TransactionSavedTemplate {
    transaction: model::Transaction,
}

/// Values rendered into the partial response used by infinite scrolling.
#[derive(Template)]
#[template(path = "dashboard/transaction_rows.html")]
struct TransactionRowsTemplate {
    transactions: Vec<model::Transaction>,
    has_more_transactions: bool,
    next_transaction_offset: i64,
}

pub async fn get(
    State(state): State<AppState>,
    ctx: RequestContext,
    session: tower_sessions::Session,
    Query(query): Query<DashboardQuery>,
) -> HttpResult {
    let Ok((user, membership)) = get_current_membership(&state.pool, &session).await else {
        return Ok(axum::response::Redirect::to("/auth/login").into_response());
    };

    let report = model::Dashboard::report(
        &state.pool,
        membership.household_id,
        user.id,
        membership.role,
        query.filters(),
    )
    .await?;
    let income = report.formatted_income();
    let expenses = report.formatted_expenses();
    let csrf_token = csrf_token(&session).await?;

    let page = DashboardTemplate {
        ctx,
        user,
        filters: query,
        chart_series: chart_series(report.line_points),
        csrf_token,
        formatted_income: income,
        formatted_expenses: expenses,
        transaction_count: report.transaction_count,
        uncategorized_count: report.uncategorized_count,
        transaction_filter_accounts: report.transaction_filter_accounts,
        transaction_filter_categories: report.transaction_filter_categories,
    };

    Ok(Html(page.render()?).into_response())
}

pub async fn transactions(
    State(state): State<AppState>,
    session: tower_sessions::Session,
    Query(query): Query<DashboardQuery>,
) -> HttpResult {
    let Ok((user, membership)) = get_current_membership(&state.pool, &session).await else {
        return Ok(axum::response::Redirect::to("/auth/login").into_response());
    };

    let page = model::Dashboard::transactions(
        &state.pool,
        membership.household_id,
        user.id,
        membership.role,
        query.filters(),
        query.offset.max(0),
        TRANSACTION_ROWS,
    )
    .await?;
    let page = TransactionRowsTemplate {
        transactions: page.transactions,
        has_more_transactions: page.has_more,
        next_transaction_offset: query.offset.max(0) + TRANSACTION_ROWS,
    };
    Ok(Html(page.render()?).into_response())
}

pub async fn edit_transaction(
    State(state): State<AppState>,
    session: tower_sessions::Session,
    Path(id): Path<i64>,
) -> HttpResult {
    let Ok((user, membership)) = get_current_membership(&state.pool, &session).await else {
        return Ok(axum::response::Redirect::to("/auth/login").into_response());
    };
    let Some(transaction) = model::Transaction::load_for_edit(
        &state.pool,
        id,
        membership.household_id,
        user.id,
        membership.role,
    )
    .await?
    else {
        return Ok(axum::response::Redirect::to("/transactions").into_response());
    };
    Ok(Html(
        TransactionFormTemplate {
            transaction,
            categories: model::Category::all(&state.pool, membership.household_id).await?,
            csrf_token: csrf_token(&session).await?,
        }
        .render()?,
    )
    .into_response())
}

pub async fn save_transaction(
    State(state): State<AppState>,
    session: tower_sessions::Session,
    Form(form): Form<TransactionForm>,
) -> HttpResult {
    let Ok((user, membership)) = get_current_membership(&state.pool, &session).await else {
        return Ok(axum::response::Redirect::to("/auth/login").into_response());
    };
    verify_csrf(&session, &form.csrf_token).await?;
    let id = form.id;
    model::Transaction::from(form)
        .save(
            &state.pool,
            membership.household_id,
            user.id,
            membership.role,
        )
        .await?;
    let transaction = model::Transaction::load_for_edit(
        &state.pool,
        id,
        membership.household_id,
        user.id,
        membership.role,
    )
    .await?
    .ok_or("Transaction was not found or cannot be edited.")?;
    Ok(Html(TransactionSavedTemplate { transaction }.render()?).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_series_only_include_expenses() {
        let point = |series: &str, transaction_type: &str, amount| model::LinePoint {
            day: "2026-03-01".into(),
            series: series.into(),
            amount,
            transaction_type: transaction_type.into(),
            original_currency: String::new(),
        };
        let series = chart_series(vec![
            point("Salary", "income", 100.0),
            point("Checking", "income", 50.0),
            point("Checking", "expense", 20.0),
            point("Card", "expense", 10.0),
        ]);

        let summary: Vec<_> = series
            .iter()
            .map(|item| (item.name.as_str(), item.points.len(), item.points[0].amount))
            .collect();
        assert_eq!(summary, [("Card", 1, 10.0), ("Checking", 1, 20.0)]);
    }

    #[test]
    fn detects_filters_other_than_the_date() {
        for (url, expected) in [
            ("/dashboard", false),
            ("/dashboard?date=2026-01", false),
            ("/dashboard?date=2026-01&date_type=billed", false),
            (
                "/dashboard?date=2026&description=&account=&category=&amount=",
                false,
            ),
            ("/dashboard?account=Checking", true),
            ("/dashboard?category=0", true),
            ("/dashboard?description=rent", true),
            ("/dashboard?date=2026&amount=10", true),
        ] {
            let query = Query::<DashboardQuery>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(query.has_transaction_filters(), expected, "{url}");
        }
    }

    #[test]
    fn filters_on_the_friendly_account_name() {
        for (url, expected) in [
            ("/transactions", None),
            ("/transactions?account=", None),
            (
                "/transactions?account=Joint%20%26%20Bills",
                Some("Joint & Bills"),
            ),
            ("/transactions?account=Alex%27s+Card", Some("Alex's Card")),
        ] {
            let query = Query::<DashboardQuery>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(query.filters().account, expected, "{url}");
        }
    }

    #[test]
    fn transactions_link_to_the_friendly_account_name() {
        let transaction = || model::Transaction {
            id: 1,
            account_id: 42,
            category_id: 0,
            transaction_type: "expense".into(),
            amount: 10.0,
            description: "Rent".into(),
            processed_at: "2026-01-02".into(),
            billed_at: None,
            account_name: "Alex's Card".into(),
            category_name: "Uncategorized".into(),
        };
        let rows = TransactionRowsTemplate {
            transactions: vec![transaction()],
            has_more_transactions: false,
            next_transaction_offset: 60,
        };
        let saved = TransactionSavedTemplate {
            transaction: transaction(),
        };
        for html in [rows.render().unwrap(), saved.render().unwrap()] {
            assert!(html.contains(r#"data-account="Alex&#39;s Card""#), "{html}");
            assert!(
                html.contains("set('account', el.dataset.account)"),
                "{html}"
            );
            assert!(!html.contains("42"), "{html}");
        }
    }

    #[test]
    fn filters_on_the_transaction_date_unless_billed_is_requested() {
        for (url, expected) in [
            ("/transactions", model::DateType::Processed),
            ("/transactions?date_type=", model::DateType::Processed),
            (
                "/transactions?date_type=processed",
                model::DateType::Processed,
            ),
            ("/transactions?date_type=billed", model::DateType::Billed),
        ] {
            let query = Query::<DashboardQuery>::try_from_uri(&url.parse().unwrap()).unwrap();
            assert_eq!(query.filters().date_type, expected, "{url}");
        }
    }

    #[test]
    fn transactions_show_the_billing_date_if_any() {
        for (billed_at, expected) in [(None, false), (Some("2026-02-10"), true)] {
            let transaction = || model::Transaction {
                id: 1,
                account_id: 42,
                category_id: 0,
                transaction_type: "expense".into(),
                amount: 10.0,
                description: "Rent".into(),
                processed_at: "2026-01-02".into(),
                billed_at: billed_at.map(str::to_owned),
                account_name: "Card".into(),
                category_name: "Uncategorized".into(),
            };
            let rows = TransactionRowsTemplate {
                transactions: vec![transaction()],
                has_more_transactions: false,
                next_transaction_offset: 60,
            };
            let saved = TransactionSavedTemplate {
                transaction: transaction(),
            };
            for html in [rows.render().unwrap(), saved.render().unwrap()] {
                assert_eq!(html.contains("Billed 2026-02-10"), expected, "{html}");
                assert_eq!(html.contains("Billed"), expected, "{html}");
            }
        }
    }

    #[test]
    fn date_pickers_show_the_inclusive_range() {
        for (date, from, to) in [
            ("2026-01-15..2026-03-10", "2026-01-15", "2026-03-10"),
            (" 2026-03 ", "2026-03-01", "2026-03-31"),
            ("2026-01-15..", "2026-01-15", ""),
            ("", "", ""),
            ("invalid", "", ""),
        ] {
            let query = DashboardQuery {
                date: date.into(),
                ..Default::default()
            };
            assert_eq!(query.date_from(), from, "{date}");
            assert_eq!(query.date_to(), to, "{date}");
        }
    }
}
