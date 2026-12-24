//! Integration tests for Sanchay's money and win-back engine, run against a
//! real (temporary, file-backed) SQLite database with all migrations applied.

use sanchay::churn::{Assessment, ChurnModel, Features, GapRuleModel};
use sanchay::config::Config;
use sanchay::ledger::{self, Entry};
use sanchay::models::RewardRule;
use sanchay::retailers::{self, RetailerError, RetailerTerms};
use sanchay::rewards::{self, IssueOutcome, RewardError, SkipReason};
use sanchay::timeutil::{month_key, DAY};
use sanchay::{auth, db, expiry, intelligence, winback};
use sqlx::SqlitePool;
use tempfile::TempDir;

const NOW: i64 = 1_790_000_000;

struct Env {
    _dir: TempDir,
    pool: SqlitePool,
    cfg: Config,
}

impl Env {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = format!("sqlite://{}/test.db", dir.path().display());
        let pool = db::connect(&url).await.expect("connect + migrate");
        let cfg = Config {
            site: sanchay::config::Site::All,
            consumer_site_url: String::new(),
            partner_site_url: String::new(),
            database_url: url,
            bind_addr: "127.0.0.1:0".to_string(),
            platform_fee_bps: 1000,
            churn_margin_pct: 25.0,
            session_days: 30,
            cookie_secure: false,
            seed_on_empty: false,
            winback_cooldown_days: 45,
            winback_max_per_180_days: 2,
            winback_max_per_run: 50,
            google_client_id: String::new(),
            google_client_secret: String::new(),
            public_base_url: String::new(),
            sms_provider: String::new(),
            twilio_account_sid: String::new(),
            twilio_auth_token: String::new(),
            twilio_from_number: String::new(),
            dev_otp_code: String::new(),
        };
        Self {
            _dir: dir,
            pool,
            cfg,
        }
    }

    async fn brand(
        &self,
        name: &str,
        rule: Option<(&str, i64)>,
        budget: Option<(i64, i64)>,
        winback_paise: i64,
        expiry_days: i64,
    ) -> i64 {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO brands (name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days, created_at)
             VALUES (?, ?, ?, 'x', ?, ?, ?, ?) RETURNING id",
        )
        .bind(name)
        .bind(name.to_lowercase().replace(' ', "-"))
        .bind(format!("{}@brand.test", name.to_lowercase().replace(' ', "")))
        .bind(format!("sk_test_{}", name.to_lowercase().replace(' ', "")))
        .bind(winback_paise)
        .bind(expiry_days)
        .bind(NOW - 400 * DAY)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        if let Some((kind, value)) = rule {
            sqlx::query(
                "INSERT INTO reward_rules (brand_id, kind, value, updated_at) VALUES (?, ?, ?, ?)",
            )
            .bind(id)
            .bind(kind)
            .bind(value)
            .bind(NOW - 400 * DAY)
            .execute(&self.pool)
            .await
            .unwrap();
        }
        if let Some((budget_paise, cap_paise)) = budget {
            self.budget(id, NOW, budget_paise, cap_paise).await;
        }
        id
    }

    async fn budget(&self, brand_id: i64, ts: i64, budget_paise: i64, cap_paise: i64) {
        sqlx::query(
            "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise) VALUES (?, ?, ?, ?)
             ON CONFLICT(brand_id, month) DO UPDATE SET budget_paise = excluded.budget_paise, per_customer_cap_paise = excluded.per_customer_cap_paise",
        )
        .bind(brand_id)
        .bind(month_key(ts))
        .bind(budget_paise)
        .bind(cap_paise)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn customer(&self, name: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO customers (name, email, password_hash, created_at) VALUES (?, ?, 'x', ?) RETURNING id",
        )
        .bind(name)
        .bind(format!("{}@c.test", name.to_lowercase().replace(' ', ".")))
        .bind(NOW - 400 * DAY)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn product(&self, brand_id: i64, name: &str, price_paise: i64) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO products (brand_id, name, price_paise, active, created_at) VALUES (?, ?, ?, 1, ?) RETURNING id",
        )
        .bind(brand_id)
        .bind(name)
        .bind(price_paise)
        .bind(NOW - 400 * DAY)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn retailer(&self, name: &str, email: &str) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO retailers (name, email, phone, city, password_hash, created_at)
             VALUES (?, ?, '', '', 'x', ?) RETURNING id",
        )
        .bind(name)
        .bind(email)
        .bind(NOW - 400 * DAY)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn link_id(&self, brand_id: i64, retailer_id: i64) -> i64 {
        sqlx::query_scalar("SELECT id FROM brand_retailers WHERE brand_id = ? AND retailer_id = ?")
            .bind(brand_id)
            .bind(retailer_id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn balance(&self, customer_id: i64, brand_id: i64) -> i64 {
        let mut conn = self.pool.acquire().await.unwrap();
        ledger::balance(&mut conn, customer_id, brand_id)
            .await
            .unwrap()
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// Insert a bare purchase row (no reward) to shape a buying history.
    async fn raw_purchase(
        &self,
        customer_id: i64,
        brand_id: i64,
        product_id: i64,
        amount: i64,
        at: i64,
    ) {
        sqlx::query(
            "INSERT INTO purchases (customer_id, brand_id, product_id, amount_paise, credits_applied_paise, purchased_at, created_at)
             VALUES (?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(customer_id)
        .bind(brand_id)
        .bind(product_id)
        .bind(amount)
        .bind(at)
        .bind(at)
        .execute(&self.pool)
        .await
        .unwrap();
    }
}

fn terms(kind: &str, value: i64, bonus_threshold_paise: i64, bonus_paise: i64) -> RetailerTerms {
    RetailerTerms {
        kind: kind.to_string(),
        value,
        bonus_threshold_paise,
        bonus_paise,
    }
}

#[test]
fn reward_math_uses_basis_points_and_rupee_parsing() {
    let rule = RewardRule {
        brand_id: 1,
        kind: "percent".to_string(),
        value: 750,
        updated_at: 0,
    };
    assert_eq!(rewards::calc_reward_paise(&rule, 100_000), 7_500);
    assert_eq!(rewards::calc_reward_paise(&rule, 49_900), 3_742);

    let fixed = RewardRule {
        brand_id: 1,
        kind: "fixed".to_string(),
        value: 4_000,
        updated_at: 0,
    };
    assert_eq!(rewards::calc_reward_paise(&fixed, 125_000), 4_000);
    assert_eq!(sanchay::money::fee_paise(7_500, 1000), 750);
    assert_eq!(sanchay::money::parse_rupees("1,250.50").unwrap(), 125_050);
    assert!(sanchay::money::parse_rupees("-5").is_err());
    assert!(sanchay::money::parse_rupees("12.345").is_err());
}

#[tokio::test]
async fn purchase_issues_reward_records_fee_and_updates_balance() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product = env.product(brand, "Monsoon Malabar", 100_000).await;

    let logged = rewards::log_purchase(&env.pool, &env.cfg, brand, customer, product, NOW)
        .await
        .unwrap();
    let issued = match &logged.outcome {
        IssueOutcome::Issued(i) => i,
        other => panic!("expected issued reward, got {other:?}"),
    };
    assert_eq!(issued.reward_paise, 10_000);
    assert_eq!(issued.fee_paise, 1_000);
    assert_eq!(env.balance(customer, brand).await, 10_000);

    // One platform fee row, 10% of the reward, linked to the reward ledger entry.
    let fee: (i64, i64, i64, i64) =
        sqlx::query_as("SELECT ledger_id, reward_paise, fee_bps, fee_paise FROM platform_fees")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(fee, (issued.ledger_id, 10_000, 1000, 1_000));

    // The earned lot carries an expiry of brand expiry days.
    let expires_at: Option<i64> = sqlx::query_scalar("SELECT expires_at FROM ledger WHERE id = ?")
        .bind(issued.ledger_id)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(expires_at, Some(NOW + 180 * DAY));

    // Fees do not reduce the brand's reward budget: the ledger only counts rewards.
    let month = month_key(NOW);
    let mut conn = env.pool.acquire().await.unwrap();
    let used = rewards::brand_month_rewards(&mut conn, brand, &month)
        .await
        .unwrap();
    assert_eq!(used, 10_000);
}

#[tokio::test]
async fn credits_are_locked_to_the_brand_that_issued_them() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Alpha Coffee",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let brand_b = env
        .brand(
            "Beta Spice",
            Some(("fixed", 1_000)),
            Some((100_000, 100_000)),
            6_000,
            180,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product_a = env.product(brand_a, "Roast", 100_000).await;
    let product_b = env.product(brand_b, "Pepper", 50_000).await;

    // Earn 10,000 paise of Alpha credits only.
    rewards::log_purchase(&env.pool, &env.cfg, brand_a, customer, product_a, NOW)
        .await
        .unwrap();
    assert_eq!(env.balance(customer, brand_a).await, 10_000);
    assert_eq!(env.balance(customer, brand_b).await, 0);

    // Alpha credits are invisible at Beta.
    let err = rewards::redeem(&env.pool, &env.cfg, customer, brand_b, product_b, 500, NOW)
        .await
        .unwrap_err();
    assert!(matches!(err, RewardError::InsufficientCredits));

    // A product from another brand is not redeemable through this brand.
    let err = rewards::redeem(&env.pool, &env.cfg, customer, brand_a, product_b, 500, NOW)
        .await
        .unwrap_err();
    assert!(matches!(err, RewardError::ProductNotFound));

    // Over-spending and non-positive amounts are rejected.
    let err = rewards::redeem(
        &env.pool, &env.cfg, customer, brand_a, product_a, 20_000, NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RewardError::InsufficientCredits));
    let err = rewards::redeem(
        &env.pool, &env.cfg, customer, brand_a, product_a, 200_000, NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, RewardError::CreditsExceedPrice));
    let err = rewards::redeem(&env.pool, &env.cfg, customer, brand_a, product_a, 0, NOW)
        .await
        .unwrap_err();
    assert!(matches!(err, RewardError::InvalidCredits));

    // A valid same-brand redemption: spend 4,000, pay 96,000 cash, earn 10% of the cash.
    let outcome = rewards::redeem(
        &env.pool,
        &env.cfg,
        customer,
        brand_a,
        product_a,
        4_000,
        NOW + 60,
    )
    .await
    .unwrap();
    assert_eq!(outcome.spent_paise, 4_000);
    assert_eq!(outcome.cash_paise, 96_000);
    assert_eq!(outcome.earned_paise, 9_600);
    assert_eq!(outcome.balance_after_paise, 10_000 - 4_000 + 9_600);
    assert_eq!(env.balance(customer, brand_a).await, 15_600);
    assert_eq!(env.balance(customer, brand_b).await, 0);

    // The redemption is recorded as a purchase with the credits applied.
    let applied: i64 =
        sqlx::query_scalar("SELECT credits_applied_paise FROM purchases WHERE id = ?")
            .bind(outcome.purchase_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(applied, 4_000);

    // Paying the full price with credits earns nothing new.
    let product_small = env.product(brand_a, "Sample", 5_000).await;
    let outcome = rewards::redeem(
        &env.pool,
        &env.cfg,
        customer,
        brand_a,
        product_small,
        5_000,
        NOW + 120,
    )
    .await
    .unwrap();
    assert_eq!(outcome.cash_paise, 0);
    assert_eq!(outcome.earned_paise, 0);
    assert_eq!(outcome.skipped, Some(SkipReason::ZeroBase));
    assert_eq!(env.balance(customer, brand_a).await, 10_600);
}

#[tokio::test]
async fn exhausted_budget_still_logs_purchase_but_skips_reward_and_fee() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Tight Budget",
            Some(("percent", 1000)),
            Some((15_000, 40_000)),
            5_000,
            180,
        )
        .await;
    let customer = env.customer("Aarav Sharma").await;
    let product = env.product(brand, "Box", 100_000).await; // 10% = 10,000 reward

    let first = rewards::log_purchase(&env.pool, &env.cfg, brand, customer, product, NOW)
        .await
        .unwrap();
    assert!(matches!(first.outcome, IssueOutcome::Issued(_)));

    // 10,000 + 10,000 > 15,000 budget.
    let second = rewards::log_purchase(&env.pool, &env.cfg, brand, customer, product, NOW + 10)
        .await
        .unwrap();
    assert!(matches!(
        second.outcome,
        IssueOutcome::Skipped(SkipReason::BudgetExhausted)
    ));

    assert_eq!(env.count("purchases").await, 2);
    assert_eq!(env.balance(customer, brand).await, 10_000);
    assert_eq!(env.count("platform_fees").await, 1);
    let rewards_issued: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ledger WHERE kind = 'earned'")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(rewards_issued, 1);

    // Raising the budget later lets the next purchase issue again, counting existing rewards.
    env.budget(brand, NOW, 100_000, 40_000).await;
    let third = rewards::log_purchase(&env.pool, &env.cfg, brand, customer, product, NOW + 20)
        .await
        .unwrap();
    match third.outcome {
        IssueOutcome::Issued(i) => assert_eq!(i.reward_paise, 10_000),
        other => panic!("expected reward after budget raise, got {other:?}"),
    }
    let month = month_key(NOW);
    let mut conn = env.pool.acquire().await.unwrap();
    assert_eq!(
        rewards::brand_month_rewards(&mut conn, brand, &month)
            .await
            .unwrap(),
        20_000
    );
}

#[tokio::test]
async fn per_customer_monthly_cap_limits_one_customer_only() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Capped",
            Some(("fixed", 4_000)),
            Some((100_000, 5_000)),
            5_000,
            180,
        )
        .await;
    let meera = env.customer("Meera Nair").await;
    let aarav = env.customer("Aarav Sharma").await;
    let product = env.product(brand, "Serum", 125_000).await;

    let first = rewards::log_purchase(&env.pool, &env.cfg, brand, meera, product, NOW)
        .await
        .unwrap();
    assert!(matches!(first.outcome, IssueOutcome::Issued(_)));

    // 4,000 already issued this month; another 4,000 would cross the 5,000 cap.
    let second = rewards::log_purchase(&env.pool, &env.cfg, brand, meera, product, NOW + 10)
        .await
        .unwrap();
    assert!(matches!(
        second.outcome,
        IssueOutcome::Skipped(SkipReason::CustomerCapReached)
    ));
    assert_eq!(env.balance(meera, brand).await, 4_000);

    // Another customer has their own cap.
    let other = rewards::log_purchase(&env.pool, &env.cfg, brand, aarav, product, NOW + 20)
        .await
        .unwrap();
    assert!(matches!(other.outcome, IssueOutcome::Issued(_)));
    assert_eq!(env.balance(aarav, brand).await, 4_000);

    // A new month resets the per-customer cap (budget carries forward).
    let next_month = NOW + 32 * DAY;
    let res = rewards::log_purchase(&env.pool, &env.cfg, brand, meera, product, next_month)
        .await
        .unwrap();
    assert!(matches!(res.outcome, IssueOutcome::Issued(_)));
    assert_eq!(env.balance(meera, brand).await, 8_000);
    assert_eq!(env.count("platform_fees").await, 3);
}

#[tokio::test]
async fn winback_flags_once_per_overdue_stretch_and_rewards_new_period() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Auric",
            Some(("percent", 500)),
            Some((400_000, 30_000)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product = env.product(brand, "Face Dew", 125_000).await;

    // Four purchases, 12 days apart, last one 34 days ago → overdue by the +25% margin.
    for ago in [70, 58, 46, 34] {
        env.raw_purchase(customer, brand, product, 125_000, NOW - ago * DAY)
            .await;
    }

    let model = GapRuleModel::new(env.cfg.churn_margin_pct);
    let first = winback::run_winback_check(&env.pool, &env.cfg, &model, NOW)
        .await
        .unwrap();
    assert_eq!(first.pairs_checked, 1);
    assert_eq!(first.overdue, 1);
    assert_eq!(first.issued, 1);
    assert_eq!(first.issued_paise, 5_000);
    assert_eq!(env.balance(customer, brand).await, 5_000);
    assert_eq!(env.count("winbacks").await, 1);
    assert_eq!(env.count("platform_fees").await, 1);
    assert_eq!(env.count("notifications").await, 1);

    let (reason, score, median, days): (String, f64, f64, f64) = sqlx::query_as(
        "SELECT reason, risk_score, median_gap_days, days_since_last FROM overdue_flags WHERE customer_id = ? AND brand_id = ?",
    )
    .bind(customer)
    .bind(brand)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(
        reason.contains("last purchase was 34 days ago"),
        "reason: {reason}"
    );
    assert!((score - 2.83).abs() < 0.02, "score: {score}");
    assert!((median - 12.0).abs() < 1e-9);
    assert!((days - 34.0).abs() < 1e-9);

    // Running again rewards nothing: same overdue period (same last purchase).
    let second = winback::run_winback_check(&env.pool, &env.cfg, &model, NOW + 3600)
        .await
        .unwrap();
    assert_eq!(second.overdue, 1);
    assert_eq!(second.issued, 0);
    assert_eq!(second.already_rewarded, 1);
    assert_eq!(env.count("winbacks").await, 1);
    assert_eq!(env.count("platform_fees").await, 1);
    assert_eq!(env.balance(customer, brand).await, 5_000);

    // A fresh purchase clears the overdue flag; the customer is no longer lapsing.
    let logged = rewards::log_purchase(
        &env.pool,
        &env.cfg,
        brand,
        customer,
        product,
        NOW + 2 * 3600,
    )
    .await
    .unwrap();
    assert!(matches!(logged.outcome, IssueOutcome::Issued(_)));
    let earned = rewards::Issued {
        ledger_id: 0,
        reward_paise: 6_250,
        fee_paise: 625,
    };
    assert_eq!(
        logged.outcome.issued().unwrap().reward_paise,
        earned.reward_paise
    );

    let after_purchase = winback::run_winback_check(&env.pool, &env.cfg, &model, NOW + 3 * 3600)
        .await
        .unwrap();
    assert_eq!(after_purchase.overdue, 0);
    assert_eq!(after_purchase.cleared, 1);
    assert_eq!(env.count("overdue_flags").await, 0);

    // 18 days after that purchase (median gap still 12 days) they are overdue again,
    // but the 45-day reward cooldown keeps win-backs occasional — no second reward yet.
    let later = NOW + 18 * DAY + 3 * 3600;
    let third = winback::run_winback_check(&env.pool, &env.cfg, &model, later)
        .await
        .unwrap();
    assert_eq!(third.overdue, 1);
    assert_eq!(third.issued, 0);
    assert_eq!(third.suppressed_cooldown, 1);
    assert_eq!(third.already_rewarded, 0);
    assert_eq!(env.count("winbacks").await, 1);
    assert_eq!(env.balance(customer, brand).await, 5_000 + 6_250);

    // Once the cooldown has passed, the still-unrewarded stretch gets its reward.
    let after_cooldown = NOW + 50 * DAY + 3 * 3600;
    let fourth = winback::run_winback_check(&env.pool, &env.cfg, &model, after_cooldown)
        .await
        .unwrap();
    assert_eq!(fourth.overdue, 1);
    assert_eq!(fourth.issued, 1);
    assert_eq!(fourth.suppressed_cooldown, 0);
    assert_eq!(env.count("winbacks").await, 2);
    assert_eq!(env.balance(customer, brand).await, 5_000 + 6_250 + 5_000);

    // That stretch is still only rewarded once.
    let repeat = winback::run_winback_check(&env.pool, &env.cfg, &model, after_cooldown + 600)
        .await
        .unwrap();
    assert_eq!(repeat.issued, 0);
    assert_eq!(repeat.already_rewarded, 1);
    assert_eq!(env.count("winbacks").await, 2);

    // A fresh purchase starts a new stretch, but two rewards already landed inside
    // the 180-day window, so the frequency guard blocks a third even after cooldown.
    env.raw_purchase(customer, brand, product, 125_000, NOW + 50 * DAY + 6 * 3600)
        .await;
    let capped_at = NOW + 96 * DAY + 8 * 3600;
    let fifth = winback::run_winback_check(&env.pool, &env.cfg, &model, capped_at)
        .await
        .unwrap();
    assert_eq!(fifth.overdue, 1);
    assert_eq!(fifth.issued, 0);
    assert_eq!(fifth.suppressed_frequency, 1);
    assert_eq!(env.count("winbacks").await, 2);
    assert_eq!(env.balance(customer, brand).await, 5_000 + 6_250 + 5_000);
}

#[tokio::test]
async fn winback_respects_budget_and_waits_instead_of_dropping_customer() {
    let env = Env::new().await;
    // Budget smaller than one win-back reward: the customer is flagged but cannot be sent one.
    let brand = env
        .brand(
            "Small Purse",
            Some(("fixed", 1_000)),
            Some((4_000, 40_000)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("Kabir Mehta").await;
    let product = env.product(brand, "Bal", 50_000).await;
    for ago in [60, 48, 36, 24] {
        env.raw_purchase(customer, brand, product, 50_000, NOW - ago * DAY)
            .await;
    }

    let model = GapRuleModel::new(25.0);
    let run = winback::run_winback_check(&env.pool, &env.cfg, &model, NOW)
        .await
        .unwrap();
    assert_eq!(run.overdue, 1);
    assert_eq!(run.issued, 0);
    assert_eq!(run.skipped_budget, 1);
    assert_eq!(env.count("overdue_flags").await, 1);
    assert_eq!(env.count("winbacks").await, 0);
    assert_eq!(env.balance(customer, brand).await, 0);
    let notified: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notifications")
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(notified, 0);

    // Notify-worthy only when a reward actually goes out. After the purse grows, the
    // still-flagged customer is retried and rewarded on the next run.
    env.budget(brand, NOW, 50_000, 40_000).await;
    let retry = winback::run_winback_check(&env.pool, &env.cfg, &model, NOW + 3600)
        .await
        .unwrap();
    assert_eq!(retry.issued, 1);
    assert_eq!(env.count("winbacks").await, 1);
    assert_eq!(env.count("notifications").await, 1);
}

#[tokio::test]
async fn expiry_consumes_oldest_credits_first_and_is_idempotent() {
    let env = Env::new().await;
    // No reward rule: redemptions spend credits without earning new ones, keeping lots simple.
    let brand = env
        .brand("Quiet Brand", None, Some((100_000, 100_000)), 500, 10)
        .await;
    let customer = env.customer("Diya Patel").await;
    let product = env.product(brand, "Thing", 50_000).await;

    let mut conn = env.pool.acquire().await.unwrap();
    let lot1 = ledger::insert_entry(
        &mut conn,
        &Entry {
            customer_id: customer,
            brand_id: brand,
            amount_paise: 2_000,
            kind: ledger::EARNED.to_string(),
            reason: "First lot".to_string(),
            purchase_id: None,
            expires_at: Some(NOW + 10 * DAY),
            expired_lot_id: None,
            created_at: NOW,
        },
    )
    .await
    .unwrap();
    let lot2 = ledger::insert_entry(
        &mut conn,
        &Entry {
            customer_id: customer,
            brand_id: brand,
            amount_paise: 2_000,
            kind: ledger::WINBACK.to_string(),
            reason: "Second lot".to_string(),
            purchase_id: None,
            expires_at: Some(NOW + 15 * DAY),
            expired_lot_id: None,
            created_at: NOW + 5 * DAY,
        },
    )
    .await
    .unwrap();
    drop(conn);

    // Spend 500 on day 6 → FIFO takes it all from lot 1, leaving 1,500 there and 2,000 in lot 2.
    let outcome = rewards::redeem(
        &env.pool,
        &env.cfg,
        customer,
        brand,
        product,
        500,
        NOW + 6 * DAY,
    )
    .await
    .unwrap();
    assert_eq!(outcome.skipped, Some(SkipReason::NoRuleConfigured));
    assert_eq!(env.balance(customer, brand).await, 3_500);

    // Nothing is due yet.
    assert_eq!(
        expiry::expire_due(&env.pool, NOW + 9 * DAY).await.unwrap(),
        0
    );

    // Day 11: lot 1's remaining 1,500 is written off, lot 2 is untouched.
    assert_eq!(
        expiry::expire_due(&env.pool, NOW + 11 * DAY).await.unwrap(),
        1
    );
    assert_eq!(env.balance(customer, brand).await, 2_000);
    let expired: Vec<(i64, Option<i64>, i64, Option<i64>)> = sqlx::query_as(
        "SELECT amount_paise, expired_lot_id, brand_id, expires_at FROM ledger WHERE kind = 'expired'",
    )
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(expired, vec![(-1_500, Some(lot1), brand, None)]);

    // Idempotent: running again on the same day writes nothing.
    assert_eq!(
        expiry::expire_due(&env.pool, NOW + 11 * DAY).await.unwrap(),
        0
    );
    assert_eq!(env.balance(customer, brand).await, 2_000);

    // Day 16: lot 2 expires in full.
    assert_eq!(
        expiry::expire_due(&env.pool, NOW + 16 * DAY).await.unwrap(),
        1
    );
    assert_eq!(env.balance(customer, brand).await, 0);
    assert_eq!(
        expiry::expire_due(&env.pool, NOW + 20 * DAY).await.unwrap(),
        0
    );
    let lot_ids: Vec<Option<i64>> =
        sqlx::query_scalar("SELECT expired_lot_id FROM ledger WHERE kind = 'expired' ORDER BY id")
            .fetch_all(&env.pool)
            .await
            .unwrap();
    assert_eq!(lot_ids, vec![Some(lot1), Some(lot2)]);
}

/// A plug-in model proving the engine depends only on the `ChurnModel` trait.
struct AlwaysOverdue;

impl ChurnModel for AlwaysOverdue {
    fn assess(&self, features: &Features) -> Assessment {
        Assessment {
            overdue: true,
            risk_score: 9.99,
            reason: format!(
                "Custom model flagged a customer with {} purchase(s)",
                features.purchase_count
            ),
        }
    }
}

#[tokio::test]
async fn churn_model_is_swappable() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Model Test",
            Some(("fixed", 1_000)),
            Some((100_000, 100_000)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("New Shopper").await;
    let product = env.product(brand, "Sample", 20_000).await;

    // One purchase 5 days ago: the default gap rule needs 3 purchases, so it stays quiet.
    env.raw_purchase(customer, brand, product, 20_000, NOW - 5 * DAY)
        .await;
    let rule = GapRuleModel::new(25.0);
    let quiet = winback::run_winback_check(&env.pool, &env.cfg, &rule, NOW)
        .await
        .unwrap();
    assert_eq!(quiet.pairs_checked, 1);
    assert_eq!(quiet.overdue, 0);
    assert_eq!(quiet.issued, 0);

    // The same data through a different `ChurnModel` is flagged and rewarded.
    let custom = winback::run_winback_check(&env.pool, &env.cfg, &AlwaysOverdue, NOW)
        .await
        .unwrap();
    assert_eq!(custom.overdue, 1);
    assert_eq!(custom.issued, 1);
    assert_eq!(env.balance(customer, brand).await, 5_000);
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM overdue_flags WHERE customer_id = ?")
            .bind(customer)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert!(reason.contains("Custom model flagged"));
}

// ---------------------------------------------------------------------------
// Retailer channel
// ---------------------------------------------------------------------------

#[tokio::test]
async fn attributed_sale_pays_percent_commission_without_touching_reward_budget() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product = env.product(brand, "Monsoon Malabar", 100_000).await;
    let retailer = env
        .retailer("Greenleaf Grocers", "hello@greenleaf.test")
        .await;

    // Invitations are case-insensitive and link existing retailers immediately.
    let outcome = retailers::invite_retailer(
        &env.pool,
        brand,
        "HELLO@Greenleaf.Test",
        &terms("percent", 300, 0, 0),
        NOW,
    )
    .await
    .unwrap();
    assert!(outcome.linked_now);
    assert_eq!(outcome.retailer_name, "Greenleaf Grocers");

    let dup = retailers::invite_retailer(
        &env.pool,
        brand,
        "hello@greenleaf.test",
        &terms("percent", 300, 0, 0),
        NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(dup, RetailerError::AlreadyLinked));

    let sale = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "MEERA.NAIR@c.test",
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(sale.customer_id, customer);
    assert_eq!(sale.customer_name, "Meera Nair");
    assert_eq!(sale.amount_paise, 100_000);
    assert_eq!(sale.commission_paise, 3_000);
    assert_eq!(sale.bonus_paise, 0);
    assert!(matches!(sale.purchase.outcome, IssueOutcome::Issued(_)));

    // The customer still earns the brand's 10% reward, and the platform fee is
    // recorded as usual. The retailer commission is a separate brand liability.
    assert_eq!(env.balance(customer, brand).await, 10_000);
    let fee: i64 = sqlx::query_scalar("SELECT fee_paise FROM platform_fees")
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(fee, 1_000);
    let month = month_key(NOW);
    let mut conn = env.pool.acquire().await.unwrap();
    let used = rewards::brand_month_rewards(&mut conn, brand, &month)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(used, 10_000);

    let earning: (String, String, i64, String) = sqlx::query_as(
        "SELECT kind, status, amount_paise, period_key FROM retailer_earnings
         WHERE purchase_id = ?",
    )
    .bind(sale.purchase.purchase_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        earning,
        (
            "commission".to_string(),
            "owed".to_string(),
            3_000,
            month.clone()
        )
    );
    let attributed: Option<i64> =
        sqlx::query_scalar("SELECT retailer_id FROM purchases WHERE id = ?")
            .bind(sale.purchase.purchase_id)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(attributed, Some(retailer));
}

#[tokio::test]
async fn fixed_commission_and_terms_edits_apply_only_to_new_sales() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Auric Botanicals",
            Some(("percent", 500)),
            Some((600_000, 400_000)),
            5_000,
            90,
        )
        .await;
    let other_brand = env
        .brand(
            "Pepper Trail",
            Some(("fixed", 4_000)),
            Some((600_000, 400_000)),
            6_000,
            365,
        )
        .await;
    let customer = env.customer("Aarav Sharma").await;
    let product = env.product(brand, "Neem Face Wash", 48_000).await;
    let retailer = env.retailer("Lotus Apothecary", "hello@lotus.test").await;

    retailers::invite_retailer(
        &env.pool,
        brand,
        "hello@lotus.test",
        &terms("fixed", 2_500, 0, 0),
        NOW,
    )
    .await
    .unwrap();
    let link_id = env.link_id(brand, retailer).await;

    let first = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "aarav.sharma@c.test",
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(first.commission_paise, 2_500);

    // Another brand cannot edit or even see this link.
    assert!(!retailers::update_terms(
        &env.pool,
        other_brand,
        link_id,
        &terms("percent", 500, 0, 0),
        NOW
    )
    .await
    .unwrap());
    let mut conn = env.pool.acquire().await.unwrap();
    assert!(retailers::load_link(&mut conn, other_brand, link_id)
        .await
        .unwrap()
        .is_none());
    drop(conn);
    assert!(
        !retailers::set_paused(&env.pool, other_brand, link_id, true, NOW)
            .await
            .unwrap()
    );

    // Switching to 5% changes the next sale; the earlier fixed earning stays.
    assert!(retailers::update_terms(
        &env.pool,
        brand,
        link_id,
        &terms("percent", 500, 0, 0),
        NOW + 10
    )
    .await
    .unwrap());
    let second = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "aarav.sharma@c.test",
        NOW + 20,
    )
    .await
    .unwrap();
    assert_eq!(second.commission_paise, 2_400);

    let earned: Vec<i64> = sqlx::query_scalar(
        "SELECT amount_paise FROM retailer_earnings WHERE retailer_id = ? ORDER BY id",
    )
    .bind(retailer)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(earned, vec![2_500, 2_400]);
    assert_eq!(env.balance(customer, brand).await, 4_800);
}

#[tokio::test]
async fn invited_email_activates_on_registration_and_creates_retailer_session() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let brand_b = env
        .brand(
            "Pepper Trail",
            Some(("fixed", 4_000)),
            Some((600_000, 400_000)),
            6_000,
            365,
        )
        .await;
    let email = "shop@harbour.test";

    for (brand, value) in [(brand_a, 300), (brand_b, 250)] {
        let outcome = retailers::invite_retailer(
            &env.pool,
            brand,
            email,
            &terms("percent", value, 0, 0),
            NOW,
        )
        .await
        .unwrap();
        assert!(!outcome.linked_now);
    }
    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM brand_retailers WHERE invited_email = ? AND status = 'invited' AND retailer_id IS NULL",
    )
    .bind(email)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(pending, 2);

    // Inviting the same pending email again on one brand is rejected.
    let dup =
        retailers::invite_retailer(&env.pool, brand_a, email, &terms("percent", 300, 0, 0), NOW)
            .await
            .unwrap_err();
    assert!(matches!(dup, RetailerError::AlreadyLinked));

    let retailer = env.retailer("Harbour Harvest", email).await;
    let joined = retailers::activate_pending_invites(
        &env.pool,
        retailer,
        "Harbour Harvest",
        email,
        NOW + DAY,
    )
    .await
    .unwrap();
    assert_eq!(joined.len(), 2);
    assert!(joined.contains(&"Malt & Moss".to_string()));
    assert!(joined.contains(&"Pepper Trail".to_string()));

    for brand in [brand_a, brand_b] {
        let mut conn = env.pool.acquire().await.unwrap();
        let link = retailers::active_link(&mut conn, brand, retailer)
            .await
            .unwrap()
            .expect("pending invitation should become an active link");
        assert_eq!(link.status, "active");
        assert_eq!(link.retailer_id, Some(retailer));
        assert_eq!(link.linked_at, Some(NOW + DAY));
    }
    let notices: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE kind = 'retailer'")
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(notices, 4);

    let token = auth::create_session(&env.pool, "retailer", retailer, 30)
        .await
        .unwrap();
    let resolved = auth::resolve_session(&env.pool, &token).await;
    assert_eq!(resolved, Some(("retailer".to_string(), retailer)));
    let loaded = auth::load_retailer(&env.pool, retailer).await.unwrap();
    assert_eq!(loaded.name, "Harbour Harvest");
    assert_eq!(loaded.email, email);
}

#[tokio::test]
async fn paused_unlinked_and_unknown_customer_sales_are_rejected() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let brand_b = env
        .brand(
            "Aurora Tea",
            Some(("percent", 500)),
            Some((600_000, 400_000)),
            5_000,
            180,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product_a = env.product(brand_a, "Monsoon Malabar", 100_000).await;
    let product_b = env.product(brand_b, "First Flush", 80_000).await;
    let retailer = env.retailer("The Spice Shelf", "shop@spice.test").await;

    // A brand that has not linked this retailer cannot take attributed sales.
    let refused = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_b,
        product_b,
        "meera.nair@c.test",
        NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(refused, RetailerError::NotLinked));
    assert_eq!(env.count("purchases").await, 0);

    retailers::invite_retailer(
        &env.pool,
        brand_a,
        "shop@spice.test",
        &terms("percent", 300, 0, 0),
        NOW,
    )
    .await
    .unwrap();
    let link_id = env.link_id(brand_a, retailer).await;

    // Unknown customer email is rejected without writing a purchase.
    let missing = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_a,
        product_a,
        "nobody@example.com",
        NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(missing, RetailerError::CustomerNotFound));
    assert_eq!(env.count("purchases").await, 0);

    // A product from another brand is refused even on an active link.
    let wrong_product = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_a,
        product_b,
        "meera.nair@c.test",
        NOW,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        wrong_product,
        RetailerError::Reward(RewardError::ProductNotFound)
    ));
    assert_eq!(env.count("purchases").await, 0);

    let first = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_a,
        product_a,
        "meera.nair@c.test",
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(first.commission_paise, 3_000);

    // Pausing blocks new sales but keeps history intact.
    assert!(
        retailers::set_paused(&env.pool, brand_a, link_id, true, NOW + 5)
            .await
            .unwrap()
    );
    let paused = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_a,
        product_a,
        "meera.nair@c.test",
        NOW + 10,
    )
    .await
    .unwrap_err();
    assert!(matches!(paused, RetailerError::NotLinked));
    assert_eq!(env.count("purchases").await, 1);
    let mut conn = env.pool.acquire().await.unwrap();
    let link = retailers::load_link(&mut conn, brand_a, link_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.status, "paused");
    drop(conn);

    assert!(
        retailers::set_paused(&env.pool, brand_a, link_id, false, NOW + 15)
            .await
            .unwrap()
    );
    let resumed = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_a,
        product_a,
        "meera.nair@c.test",
        NOW + 20,
    )
    .await
    .unwrap();
    assert_eq!(resumed.commission_paise, 3_000);
    assert_eq!(env.count("purchases").await, 2);
    assert_eq!(env.balance(customer, brand_a).await, 20_000);
    assert_eq!(env.balance(customer, brand_b).await, 0);
}

#[tokio::test]
async fn monthly_bonus_is_earned_once_per_month_and_resets_next_month() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((6_000_000, 4_000_000)),
            7_500,
            180,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product = env.product(brand, "Monsoon Malabar", 60_000).await;
    let retailer = env
        .retailer("Greenleaf Grocers", "hello@greenleaf.test")
        .await;
    retailers::invite_retailer(
        &env.pool,
        brand,
        "hello@greenleaf.test",
        &terms("percent", 500, 100_000, 50_000),
        NOW,
    )
    .await
    .unwrap();

    let sale1 = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "meera.nair@c.test",
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(sale1.commission_paise, 3_000);
    assert_eq!(sale1.bonus_paise, 0);
    assert_eq!(sale1.month_sales_paise, 60_000);

    let sale2 = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "meera.nair@c.test",
        NOW + 3_600,
    )
    .await
    .unwrap();
    assert_eq!(sale2.commission_paise, 3_000);
    assert_eq!(sale2.bonus_paise, 50_000);
    assert_eq!(sale2.month_sales_paise, 120_000);
    assert_eq!(sale2.bonus_threshold_paise, 100_000);

    let sale3 = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "meera.nair@c.test",
        NOW + 7_200,
    )
    .await
    .unwrap();
    assert_eq!(sale3.bonus_paise, 0);

    let next_month = NOW + 40 * DAY;
    assert_ne!(month_key(NOW), month_key(next_month));
    let sale4 = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "meera.nair@c.test",
        next_month,
    )
    .await
    .unwrap();
    assert_eq!(sale4.bonus_paise, 0);
    let sale5 = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand,
        product,
        "meera.nair@c.test",
        next_month + 3_600,
    )
    .await
    .unwrap();
    assert_eq!(sale5.bonus_paise, 50_000);

    let bonuses: Vec<(String, i64, Option<i64>)> = sqlx::query_as(
        "SELECT period_key, amount_paise, purchase_id FROM retailer_earnings
         WHERE retailer_id = ? AND kind = 'bonus' ORDER BY id",
    )
    .bind(retailer)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        bonuses,
        vec![
            (month_key(NOW), 50_000, None),
            (month_key(next_month), 50_000, None)
        ]
    );
    let commissions: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM retailer_earnings WHERE retailer_id = ? AND kind = 'commission'",
    )
    .bind(retailer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(commissions, 5);
    assert_eq!(env.balance(customer, brand).await, 30_000);
}

#[tokio::test]
async fn payout_marks_only_that_brands_owed_earnings_paid_and_cannot_repeat() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let brand_b = env
        .brand(
            "Pepper Trail",
            Some(("fixed", 4_000)),
            Some((600_000, 400_000)),
            6_000,
            365,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product_a = env.product(brand_a, "Monsoon Malabar", 100_000).await;
    let product_b = env.product(brand_b, "Malabar Pepper", 100_000).await;
    let retailer = env
        .retailer("Greenleaf Grocers", "hello@greenleaf.test")
        .await;
    let stranger = env.retailer("No Link Shop", "nolink@shop.test").await;

    for (brand, value) in [(brand_a, 300), (brand_b, 300)] {
        retailers::invite_retailer(
            &env.pool,
            brand,
            "hello@greenleaf.test",
            &terms("percent", value, 0, 0),
            NOW,
        )
        .await
        .unwrap();
    }
    for ts in [NOW, NOW + 60] {
        retailers::log_sale(
            &env.pool,
            &env.cfg,
            retailer,
            brand_a,
            product_a,
            "meera.nair@c.test",
            ts,
        )
        .await
        .unwrap();
    }
    retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        brand_b,
        product_b,
        "meera.nair@c.test",
        NOW + 120,
    )
    .await
    .unwrap();

    let missing = retailers::record_payout(&env.pool, brand_a, retailer, "   ", "note", NOW + 200)
        .await
        .unwrap_err();
    assert!(matches!(missing, RetailerError::MissingReference));
    let not_linked =
        retailers::record_payout(&env.pool, brand_a, stranger, "UTR-1", "note", NOW + 200)
            .await
            .unwrap_err();
    assert!(matches!(not_linked, RetailerError::NotFound));

    let payout = retailers::record_payout(
        &env.pool,
        brand_a,
        retailer,
        "UTR-123",
        "August settlement",
        NOW + 200,
    )
    .await
    .unwrap();
    assert_eq!(payout.amount_paise, 6_000);
    assert_eq!(payout.earnings_count, 2);
    let stored: (i64, i64, i64, String, String, i64) = sqlx::query_as(
        "SELECT brand_id, retailer_id, amount_paise, reference, note, created_at
         FROM retailer_payouts WHERE id = ?",
    )
    .bind(payout.payout_id)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            brand_a,
            retailer,
            6_000,
            "UTR-123".to_string(),
            "August settlement".to_string(),
            NOW + 200
        )
    );

    let paid_a: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT status, payout_id, paid_at FROM retailer_earnings WHERE brand_id = ? AND retailer_id = ?",
    )
    .bind(brand_a)
    .bind(retailer)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(paid_a.len(), 2);
    for row in paid_a {
        assert_eq!(row.0, "paid");
        assert_eq!(row.1, Some(payout.payout_id));
        assert_eq!(row.2, Some(NOW + 200));
    }
    let owed_b: Vec<(String, Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT status, payout_id, paid_at FROM retailer_earnings WHERE brand_id = ? AND retailer_id = ?",
    )
    .bind(brand_b)
    .bind(retailer)
    .fetch_all(&env.pool)
    .await
    .unwrap();
    assert_eq!(owed_b, vec![("owed".to_string(), None, None)]);

    let again = retailers::record_payout(&env.pool, brand_a, retailer, "UTR-124", "", NOW + 300)
        .await
        .unwrap_err();
    assert!(matches!(again, RetailerError::NothingOwed));

    let payout_b = retailers::record_payout(&env.pool, brand_b, retailer, "UPI-999", "", NOW + 300)
        .await
        .unwrap();
    assert_eq!(payout_b.amount_paise, 3_000);
    assert_eq!(payout_b.earnings_count, 1);

    // Paying commission never reduces the customer reward budget.
    let month = month_key(NOW + 120);
    let mut conn = env.pool.acquire().await.unwrap();
    let used_a = rewards::brand_month_rewards(&mut conn, brand_a, &month)
        .await
        .unwrap();
    let used_b = rewards::brand_month_rewards(&mut conn, brand_b, &month)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(used_a, 20_000);
    assert_eq!(used_b, 4_000);
    assert_eq!(env.balance(customer, brand_a).await, 20_000);
    assert_eq!(env.balance(customer, brand_b).await, 4_000);
}

#[tokio::test]
async fn skipped_reward_budget_or_customer_cap_still_records_sale_and_commission() {
    let env = Env::new().await;
    let low_budget = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((500, 400_000)),
            7_500,
            180,
        )
        .await;
    let low_cap = env
        .brand(
            "Auric Botanicals",
            Some(("percent", 1000)),
            Some((600_000, 500)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product_a = env.product(low_budget, "Monsoon Malabar", 100_000).await;
    let product_b = env.product(low_cap, "Neem Face Wash", 100_000).await;
    let retailer = env.retailer("Cauvery Naturals", "hello@cauvery.test").await;
    for brand in [low_budget, low_cap] {
        retailers::invite_retailer(
            &env.pool,
            brand,
            "hello@cauvery.test",
            &terms("percent", 300, 0, 0),
            NOW,
        )
        .await
        .unwrap();
    }

    let sale_a = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        low_budget,
        product_a,
        "meera.nair@c.test",
        NOW,
    )
    .await
    .unwrap();
    assert!(matches!(
        sale_a.purchase.outcome,
        IssueOutcome::Skipped(SkipReason::BudgetExhausted)
    ));
    assert_eq!(sale_a.commission_paise, 3_000);

    let sale_b = retailers::log_sale(
        &env.pool,
        &env.cfg,
        retailer,
        low_cap,
        product_b,
        "meera.nair@c.test",
        NOW + 5,
    )
    .await
    .unwrap();
    assert!(matches!(
        sale_b.purchase.outcome,
        IssueOutcome::Skipped(SkipReason::CustomerCapReached)
    ));
    assert_eq!(sale_b.commission_paise, 3_000);

    // Both purchases are attributed and recorded even though rewards were skipped.
    let purchased: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM purchases WHERE retailer_id = ? AND customer_id = ?",
    )
    .bind(retailer)
    .bind(customer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(purchased, 2);
    assert_eq!(env.count("ledger").await, 0);
    assert_eq!(env.count("platform_fees").await, 0);
    let owed: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(amount_paise), 0) FROM retailer_earnings
         WHERE retailer_id = ? AND status = 'owed'",
    )
    .bind(retailer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(owed, (2, 6_000));
    assert_eq!(env.balance(customer, low_budget).await, 0);
    assert_eq!(env.balance(customer, low_cap).await, 0);
}

#[tokio::test]
async fn manual_credit_adjustments_are_brand_locked_and_do_not_touch_budget_or_fees() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let brand_b = env
        .brand(
            "Auric Botanicals",
            Some(("percent", 1000)),
            Some((600_000, 400_000)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("Meera Nair").await;
    let product_a = env.product(brand_a, "Monsoon Malabar", 100_000).await;
    let product_b = env.product(brand_b, "Neem Face Wash", 60_000).await;

    let logged = rewards::log_purchase(&env.pool, &env.cfg, brand_a, customer, product_a, NOW)
        .await
        .unwrap();
    assert!(matches!(logged.outcome, IssueOutcome::Issued(_)));
    assert_eq!(env.balance(customer, brand_a).await, 10_000);
    let fees_before: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(fee_paise), 0) FROM platform_fees WHERE brand_id = ?",
    )
    .bind(brand_a)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(fees_before, (1, 1_000));

    // Positive adjustment appends an `adjusted` ledger row with no expiry.
    let after_credit = rewards::adjust_credits(
        &env.pool,
        brand_a,
        customer,
        5_000,
        "  Goodwill  ",
        NOW + 10,
    )
    .await
    .unwrap();
    assert_eq!(after_credit, 15_000);
    let adjusted_kind: String = sqlx::query_scalar(
        "SELECT kind FROM ledger WHERE brand_id = ? AND customer_id = ? AND kind = 'adjusted'",
    )
    .bind(brand_a)
    .bind(customer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(adjusted_kind, "adjusted");
    let reason: String = sqlx::query_scalar(
        "SELECT reason FROM ledger WHERE brand_id = ? AND customer_id = ? AND kind = 'adjusted'",
    )
    .bind(brand_a)
    .bind(customer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(reason.contains("Goodwill"));
    let expires: Option<i64> = sqlx::query_scalar(
        "SELECT expires_at FROM ledger WHERE brand_id = ? AND customer_id = ? AND kind = 'adjusted'",
    )
    .bind(brand_a)
    .bind(customer)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert!(expires.is_none());

    // Negative adjustment can debit up to the existing balance, never below zero.
    let after_debit =
        rewards::adjust_credits(&env.pool, brand_a, customer, -3_000, "Correction", NOW + 20)
            .await
            .unwrap();
    assert_eq!(after_debit, 12_000);
    let err = rewards::adjust_credits(&env.pool, brand_a, customer, -12_001, "Too big", NOW + 30)
        .await
        .unwrap_err();
    assert!(matches!(err, rewards::AdjustError::InsufficientBalance));
    assert_eq!(env.balance(customer, brand_a).await, 12_000);
    let err = rewards::adjust_credits(&env.pool, brand_a, customer, 0, "Zero", NOW + 40)
        .await
        .unwrap_err();
    assert!(matches!(err, rewards::AdjustError::InvalidAmount));
    let err = rewards::adjust_credits(
        &env.pool,
        brand_a,
        customer,
        100_000_001,
        "Too large",
        NOW + 50,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, rewards::AdjustError::AmountTooLarge));

    // Credits and debits are scoped to the issuing brand.
    assert_eq!(env.balance(customer, brand_b).await, 0);
    let err = rewards::adjust_credits(&env.pool, brand_b, customer, -100, "Not there", NOW + 60)
        .await
        .unwrap_err();
    assert!(matches!(err, rewards::AdjustError::InsufficientBalance));
    let b_balance =
        rewards::adjust_credits(&env.pool, brand_b, customer, 2_000, "Welcome", NOW + 70)
            .await
            .unwrap();
    assert_eq!(b_balance, 2_000);
    assert_eq!(env.balance(customer, brand_a).await, 12_000);
    let _ = product_b;

    // Adjustments are outside the reward budget and fee engine.
    let fees_after: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(fee_paise), 0) FROM platform_fees WHERE brand_id = ?",
    )
    .bind(brand_a)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(fees_after, fees_before);
    let month = month_key(NOW);
    let mut conn = env.pool.acquire().await.unwrap();
    let rewards_used = rewards::brand_month_rewards(&mut conn, brand_a, &month)
        .await
        .unwrap();
    drop(conn);
    assert_eq!(rewards_used, 10_000);
}

#[tokio::test]
async fn intelligence_trains_persists_and_reports_ml_signals() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Malt & Moss",
            Some(("percent", 1000)),
            Some((6_000_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let product_a = env.product(brand, "Monsoon Malabar", 90_000).await;
    let product_b = env.product(brand, "Coorg Honey", 70_000).await;
    let product_c = env.product(brand, "Nilgiri Green", 50_000).await;

    // 10 engaged/lapsing customers buy A and B; 4 customers buy only C. The
    // lapsing cohort stopped 75 days ago so the training labels contain both
    // churners and retained buyers.
    for idx in 0..10 {
        let customer = env.customer(&format!("Regular {idx}")).await;
        let lapsing = idx >= 5;
        let last_offset = if lapsing { 75 } else { 5 + (idx as i64 % 3) };
        let step = if lapsing { 15 } else { 12 };
        for j in 0..6i64 {
            let at = NOW - (last_offset + j * step) * DAY;
            env.raw_purchase(customer, brand, product_a, 90_000, at)
                .await;
            env.raw_purchase(customer, brand, product_b, 70_000, at + 60)
                .await;
        }
    }
    for idx in 0..4 {
        let customer = env.customer(&format!("Green {idx}")).await;
        for j in 0..4i64 {
            let at = NOW - (10 + j * 15) * DAY;
            env.raw_purchase(customer, brand, product_c, 50_000, at)
                .await;
        }
    }

    let first = intelligence::train_and_save_model(&env.pool, brand, NOW)
        .await
        .unwrap();
    assert_eq!(first.version, 1);
    assert!(first.algorithm.contains("logistic"));
    assert!(first.samples >= 8);
    assert_eq!(first.weights.len(), 6);
    assert!(first.metrics.samples_total > 0);

    let second = intelligence::train_and_save_model(&env.pool, brand, NOW + 60)
        .await
        .unwrap();
    assert_eq!(second.version, 2);
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ml_models WHERE brand_id = ?")
        .bind(brand)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert_eq!(stored, 2);

    let brand_model = auth::load_brand(&env.pool, brand).await.unwrap();
    let report = intelligence::build_report(&env.pool, &brand_model, &env.cfg, NOW + 120)
        .await
        .unwrap();
    assert_eq!(report.model.version, second.version);
    assert_eq!(report.portfolio.customers, 14);
    assert!(!report.segments.is_empty());
    assert!(report.customers.iter().all(|c| !c.segment_key.is_empty()));
    assert!(report.segments.iter().map(|s| s.customers).sum::<usize>() == 14);
    assert!(report
        .customers
        .iter()
        .all(|c| c.churn_probability >= 0.0 && c.churn_probability <= 1.0));
    let lapsing_avg = report
        .customers
        .iter()
        .filter(|c| {
            c.name.starts_with("Regular") && {
                c.name
                    .rsplit(' ')
                    .next()
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| n >= 5)
            }
        })
        .map(|c| c.churn_probability)
        .sum::<f64>()
        / 5.0;
    let active_avg = report
        .customers
        .iter()
        .filter(|c| {
            c.name.starts_with("Regular") && {
                c.name
                    .rsplit(' ')
                    .next()
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| n < 5)
            }
        })
        .map(|c| c.churn_probability)
        .sum::<f64>()
        / 5.0;
    assert!(
        lapsing_avg > active_avg,
        "lapsing cohort should score higher risk ({lapsing_avg} vs {active_avg})"
    );
    assert!(report.budget_forecast.budget_paise == Some(6_000_000));
    assert!(!report.budget_forecast.status.is_empty());
    assert!(!report.product_affinity.is_empty());
    assert!(report.product_affinity[0].lift > 1.0);
    assert!(report.budget_forecast.days_in_month >= 28);

    // Expanded ML suite: response forecast, demand/frequency, win-back scoring and budget plan.
    assert!(report.response_model.version >= 1);
    assert!(report.response_model.weeks >= 3);
    assert!(report.response_model.samples >= 3);
    assert!(report.budget_plan.forecast_next_30d_sales_paise > 0);
    assert!(report.budget_plan.forecast_next_90d_sales_paise > 0);
    assert!(!report.products.is_empty());
    assert!(report.products.iter().any(|p| p.name == "Monsoon Malabar"));
    assert!(report.products[0].units_90d > 0);
    assert!(report.products[0].unique_buyers_90d > 0);
    assert!(report.products[0].forecast_30d_units >= 0.0);
    assert!(report.products[0].top_buyers.len() <= 3);
    assert!(report
        .customers
        .iter()
        .all(|c| c.orders_per_month > 0.0 && c.favourite_share_pct > 0.0));
    assert!(report
        .budget_plan
        .reasons
        .iter()
        .any(|r| r.contains("Sales forecast")));
    assert!(report.budget_plan.recommended_budget_paise > 0);
    assert!(report.budget_plan.recommended_cap_paise > 0);
    assert!(report.budget_plan.recommended_winback_paise > 0);
    assert_eq!(
        report.winback_plan.policy.cooldown_days,
        env.cfg.winback_cooldown_days
    );
    assert_eq!(
        report.winback_plan.policy.max_per_180_days,
        env.cfg.winback_max_per_180_days
    );
    assert_eq!(
        report.winback_plan.eligible_count
            + report.winback_plan.suppressed_cooldown
            + report.winback_plan.suppressed_frequency
            + report.winback_plan.suppressed_value,
        report.winback_plan.decisions.len()
    );

    let kinds: i64 =
        sqlx::query_scalar("SELECT COUNT(DISTINCT model_kind) FROM ml_models WHERE brand_id = ?")
            .bind(brand)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(kinds, 3);

    // Applying the recommendation writes this month's budget + cap and the brand win-back reward.
    intelligence::apply_budget_plan(&env.pool, brand, &report.budget_plan, NOW + 120)
        .await
        .unwrap();
    let saved: (i64, i64, i64) = sqlx::query_as(
        "SELECT b.budget_paise, b.per_customer_cap_paise, br.winback_paise
         FROM budgets b JOIN brands br ON br.id = b.brand_id
         WHERE b.brand_id = ? AND b.month = ?",
    )
    .bind(brand)
    .bind(month_key(NOW + 120))
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(saved.0, report.budget_plan.recommended_budget_paise);
    assert_eq!(saved.1, report.budget_plan.recommended_cap_paise);
    assert_eq!(saved.2, report.budget_plan.recommended_winback_paise);

    // The learned model is blended into the win-back sweep and persists flags.
    let rule = GapRuleModel::new(env.cfg.churn_margin_pct);
    let summary = winback::run_winback_check_hybrid(&env.pool, &env.cfg, &rule, NOW + 180)
        .await
        .unwrap();
    assert!(summary.overdue >= 5);
    let flags: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM overdue_flags WHERE brand_id = ?")
        .bind(brand)
        .fetch_one(&env.pool)
        .await
        .unwrap();
    assert!(flags >= 5);
}

#[tokio::test]
async fn ml_budget_plan_flags_low_and_high_budgets_with_exact_recommendations() {
    let env = Env::new().await;
    let product_owner = env
        .brand(
            "Low Budget",
            Some(("percent", 1000)),
            Some((1_000, 1_000)),
            5_000,
            90,
        )
        .await;
    let high_brand = env
        .brand(
            "High Budget",
            Some(("percent", 1000)),
            Some((100_000_000, 10_000_000)),
            5_000,
            90,
        )
        .await;
    let name = env.customer("Regular Buyer").await;
    let product_a = env.product(product_owner, "Daily Brew", 50_000).await;
    let product_b = env.product(high_brand, "Daily Brew", 50_000).await;
    for j in 0..8i64 {
        let at = NOW - (2 + j * 12) * DAY;
        env.raw_purchase(name, product_owner, product_a, 50_000, at)
            .await;
        env.raw_purchase(name, high_brand, product_b, 50_000, at)
            .await;
    }
    let low_model = auth::load_brand(&env.pool, product_owner).await.unwrap();
    let high_model = auth::load_brand(&env.pool, high_brand).await.unwrap();
    let low_report = intelligence::build_report(&env.pool, &low_model, &env.cfg, NOW)
        .await
        .unwrap();
    let high_report = intelligence::build_report(&env.pool, &high_model, &env.cfg, NOW)
        .await
        .unwrap();

    assert_eq!(low_report.budget_plan.health, "low");
    assert_eq!(low_report.budget_plan.action, "increase");
    assert!(
        low_report.budget_plan.recommended_budget_paise > 1_000,
        "low budget must be raised: {}",
        low_report.budget_plan.recommended_budget_paise
    );
    assert_eq!(high_report.budget_plan.health, "high");
    assert_eq!(high_report.budget_plan.action, "reduce");
    assert!(
        high_report.budget_plan.recommended_budget_paise < 100_000_000,
        "high budget must be reduced: {}",
        high_report.budget_plan.recommended_budget_paise
    );
    assert!(high_report.budget_plan.projected_fee_income_paise > 0);
    assert!(high_report.budget_plan.forecast_next_30d_sales_paise > 0);

    intelligence::apply_budget_plan(&env.pool, product_owner, &low_report.budget_plan, NOW)
        .await
        .unwrap();
    let (budget, cap): (i64, i64) = sqlx::query_as(
        "SELECT budget_paise, per_customer_cap_paise FROM budgets WHERE brand_id = ? AND month = ?",
    )
    .bind(product_owner)
    .bind(month_key(NOW))
    .fetch_one(&env.pool)
    .await
    .unwrap();
    assert_eq!(budget, low_report.budget_plan.recommended_budget_paise);
    assert_eq!(cap, low_report.budget_plan.recommended_cap_paise);
    let brand_row = auth::load_brand(&env.pool, product_owner).await.unwrap();
    assert_eq!(
        brand_row.winback_paise,
        low_report.budget_plan.recommended_winback_paise
    );
}

#[tokio::test]
async fn winback_check_for_one_brand_never_touches_another_brand() {
    let env = Env::new().await;
    let brand_a = env
        .brand(
            "Brand A",
            Some(("percent", 500)),
            Some((400_000, 30_000)),
            5_000,
            90,
        )
        .await;
    let brand_b = env
        .brand(
            "Brand B",
            Some(("percent", 500)),
            Some((400_000, 30_000)),
            5_000,
            90,
        )
        .await;
    let customer = env.customer("Shared Buyer").await;
    let product_a = env.product(brand_a, "A Product", 125_000).await;
    let product_b = env.product(brand_b, "B Product", 125_000).await;

    // The same customer is overdue with both brands at the same time.
    for ago in [70, 58, 46, 34] {
        env.raw_purchase(customer, brand_a, product_a, 125_000, NOW - ago * DAY)
            .await;
        env.raw_purchase(customer, brand_b, product_b, 125_000, NOW - ago * DAY)
            .await;
    }

    let model = GapRuleModel::new(env.cfg.churn_margin_pct);
    let summary =
        winback::run_winback_check_hybrid_for_brand(&env.pool, &env.cfg, &model, brand_a, NOW)
            .await
            .unwrap();

    // Only brand A's relationship was even examined.
    assert_eq!(summary.pairs_checked, 1);
    assert_eq!(summary.overdue, 1);
    let flags_a: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM overdue_flags WHERE customer_id = ? AND brand_id = ?",
    )
    .bind(customer)
    .bind(brand_a)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let flags_b: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM overdue_flags WHERE customer_id = ? AND brand_id = ?",
    )
    .bind(customer)
    .bind(brand_b)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let winbacks_b: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM winbacks WHERE customer_id = ? AND brand_id = ?")
            .bind(customer)
            .bind(brand_b)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(flags_a, 1);
    assert_eq!(flags_b, 0);
    assert_eq!(winbacks_b, 0);
    assert_eq!(env.balance(customer, brand_b).await, 0);

    // Running brand B's sweep later only touches brand B and does not duplicate A.
    let winbacks_a_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM winbacks WHERE customer_id = ? AND brand_id = ?")
            .bind(customer)
            .bind(brand_a)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    let summary_b =
        winback::run_winback_check_hybrid_for_brand(&env.pool, &env.cfg, &model, brand_b, NOW + 60)
            .await
            .unwrap();
    assert_eq!(summary_b.pairs_checked, 1);
    let flags_b_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM overdue_flags WHERE customer_id = ? AND brand_id = ?",
    )
    .bind(customer)
    .bind(brand_b)
    .fetch_one(&env.pool)
    .await
    .unwrap();
    let winbacks_a_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM winbacks WHERE customer_id = ? AND brand_id = ?")
            .bind(customer)
            .bind(brand_a)
            .fetch_one(&env.pool)
            .await
            .unwrap();
    assert_eq!(flags_b_after, 1);
    assert_eq!(winbacks_a_after, winbacks_a_before);
}

#[tokio::test]
async fn ml_models_retrain_when_stale_and_report_honest_metrics() {
    let env = Env::new().await;
    let brand = env
        .brand(
            "Stale Check",
            Some(("percent", 1000)),
            Some((6_000_000, 400_000)),
            7_500,
            180,
        )
        .await;
    let product = env.product(brand, "Weekly Blend", 90_000).await;
    let customer = env.customer("Weekly Buyer").await;

    // 12 weekly purchases so the weekly response model has real history.
    for w in 0..12i64 {
        let amount = 90_000 + (w % 4) * 20_000;
        env.raw_purchase(customer, brand, product, amount, NOW - (w * 7 + 1) * DAY)
            .await;
    }

    let churn = intelligence::ensure_model(&env.pool, brand, NOW)
        .await
        .unwrap();
    let again = intelligence::ensure_model(&env.pool, brand, NOW + 60)
        .await
        .unwrap();
    assert_eq!(again.version, churn.version, "fresh model should be reused");
    let stale = intelligence::ensure_model(&env.pool, brand, NOW + 2 * DAY)
        .await
        .unwrap();
    assert_eq!(
        stale.version,
        churn.version + 1,
        "stale model should retrain after the freshness window"
    );

    let response = intelligence::ensure_response_model(&env.pool, brand, NOW)
        .await
        .unwrap();
    assert!(response.weeks >= 12);
    assert!(response.samples >= 10, "samples: {}", response.samples);
    assert_eq!(response.evaluation, "time_ordered_holdout");
    assert!(!response.fallback);
    assert!(response.reward_elasticity >= 0.0 && response.reward_elasticity <= 1.2);
    assert!(response.mae_paise >= 0);
    assert!(response.mape_pct.is_finite() && response.mape_pct >= 0.0);
    assert!(response.r2.is_finite() && response.r2 <= 1.0);
    let same = intelligence::ensure_response_model(&env.pool, brand, NOW + 60)
        .await
        .unwrap();
    assert_eq!(same.version, response.version);
    let retrained = intelligence::ensure_response_model(&env.pool, brand, NOW + 2 * DAY)
        .await
        .unwrap();
    assert_eq!(retrained.version, response.version + 1);

    let winback = intelligence::ensure_winback_model(&env.pool, brand, NOW)
        .await
        .unwrap();
    assert!(winback.fallback, "no observed win-back outcomes yet");
    assert!((winback.reward_elasticity - response.reward_elasticity).abs() < 1e-9);
    let same_winback = intelligence::ensure_winback_model(&env.pool, brand, NOW + 60)
        .await
        .unwrap();
    assert_eq!(same_winback.version, winback.version);
    let stale_winback = intelligence::ensure_winback_model(&env.pool, brand, NOW + 2 * DAY)
        .await
        .unwrap();
    assert_eq!(stale_winback.version, winback.version + 1);

    // Fewer than 4 weeks honestly falls back rather than inventing a backtest.
    let thin_brand = env
        .brand("Thin History", Some(("percent", 1000)), None, 5_000, 90)
        .await;
    let thin_product = env.product(thin_brand, "Sample", 50_000).await;
    let thin_customer = env.customer("Thin Buyer").await;
    env.raw_purchase(thin_customer, thin_brand, thin_product, 50_000, NOW - DAY)
        .await;
    let thin = intelligence::ensure_response_model(&env.pool, thin_brand, NOW)
        .await
        .unwrap();
    assert!(thin.fallback);
    assert_ne!(thin.evaluation, "time_ordered_holdout");
    assert_eq!(thin.reward_elasticity, 0.30);
    assert!(!thin.reward_elasticity_learned);
}
