//! Demo data: three brands, about fifty customers, six months of purchases with
//! rewards, fees, some credit redemptions, expiry runs, and — after the seeded
//! history is in place — a real win-back check so the dashboard looks alive on
//! day one.
//!
//! Seeding is deterministic (fixed RNG seed). All demo accounts use the password
//! `demo1234`. The featured customer `meera.nair@example.com` is a loyal coffee
//! buyer (with a healthy balance to redeem), lapsing with the skincare brand
//! (so she has a win-back reward waiting), and a regular spice buyer.

use std::collections::HashMap;

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use sqlx::SqlitePool;

use crate::auth;
use crate::churn::GapRuleModel;
use crate::config::Config;
use crate::expiry;
use crate::rewards;
use crate::timeutil::{month_key, now_ts, shift_month, DAY};
use crate::winback;

pub const DEMO_PASSWORD: &str = "demo1234";

struct BrandSeed {
    name: &'static str,
    slug: &'static str,
    email: &'static str,
    rule_kind: &'static str,
    /// percent: basis points; fixed: paise.
    rule_value: i64,
    budget_paise: i64,
    cap_paise: i64,
    winback_paise: i64,
    expiry_days: i64,
    products: &'static [(&'static str, i64)],
}

const BRANDS: &[BrandSeed] = &[
    BrandSeed {
        name: "Malt & Moss",
        slug: "malt-moss",
        email: "hello@maltandmoss.in",
        rule_kind: "percent",
        rule_value: 1000,
        budget_paise: 6_000_000,
        cap_paise: 40_000,
        winback_paise: 7_500,
        expiry_days: 180,
        products: &[
            ("Monsoon Malabar — 250g", 48_000),
            ("Attikan Estate — 250g", 56_000),
            ("Cold Brew Concentrate", 39_000),
            ("Kadandalu Filter Pack", 54_000),
            ("Copper Pour-Over Kettle", 185_000),
            ("Monsoon Malabar — 1kg", 168_000),
        ],
    },
    BrandSeed {
        name: "Auric Botanicals",
        slug: "auric-botanicals",
        email: "hello@auricbotanicals.in",
        rule_kind: "fixed",
        rule_value: 4_000,
        budget_paise: 4_000_000,
        cap_paise: 30_000,
        winback_paise: 5_000,
        expiry_days: 90,
        products: &[
            ("Kumkumadi Face Dew — 30ml", 125_000),
            ("Sandalwood Overnight Mask", 98_000),
            ("Neem & Tulsi Clay Wash", 45_000),
            ("Rose Attar Toner", 72_000),
            ("Saffron Eye Balm", 110_000),
        ],
    },
    BrandSeed {
        name: "Pepper Trail",
        slug: "pepper-trail",
        email: "hello@peppertrail.in",
        rule_kind: "percent",
        rule_value: 750,
        budget_paise: 2_500_000,
        cap_paise: 25_000,
        winback_paise: 6_000,
        expiry_days: 365,
        products: &[
            ("Malabar Black Pepper — 100g", 22_000),
            ("Byadgi Chilli Flakes", 18_000),
            ("Wild Forest Honey — 250g", 42_000),
            ("Guntur Podi Masala", 16_000),
            ("Kodagu Cardamom — 50g", 34_000),
            ("Trial Pack — 3 Spice Blends", 49_900),
        ],
    },
];

const CUSTOMER_NAMES: &[&str] = &[
    "Meera Nair",
    "Aarav Sharma",
    "Diya Patel",
    "Kabir Mehta",
    "Ananya Iyer",
    "Rohan Desai",
    "Isha Kulkarni",
    "Vivaan Reddy",
    "Arjun Verma",
    "Kavya Menon",
    "Aditya Rao",
    "Saanvi Joshi",
    "Rishabh Gupta",
    "Anika Bose",
    "Dev Malhotra",
    "Tara Pillai",
    "Karan Chawla",
    "Nandini Krishnan",
    "Yash Thakur",
    "Priya Sundaram",
    "Neel Kapoor",
    "Riya Chatterjee",
    "Ansh Agarwal",
    "Mira Dsouza",
    "Siddharth Naidu",
    "Ahana Ghosh",
    "Rudra Shetty",
    "Ishita Bansal",
    "Manav Kohli",
    "Zoya Khan",
    "Pranav Hegde",
    "Sana Qureshi",
    "Dhruv Saxena",
    "Leela Varma",
    "Aryan Mishra",
    "Trisha Balan",
    "Vikram Rathore",
    "Pooja Menon",
    "Sameer Jain",
    "Nikita Roy",
    "Omkar Joshi",
    "Bhavna Shah",
    "Tanmay Dubey",
    "Charvi Nambiar",
    "Farhan Ali",
    "Gauri Kulkarni",
    "Jatin Bhatia",
    "Lavanya Subramanian",
    "Mihir Gokhale",
    "Naina Arora",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Profile {
    Loyal,
    Regular,
    Lapsing,
    New,
    Dormant,
}

fn email_for(name: &str) -> String {
    let mut local = String::new();
    let mut last_was_dot = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            local.push(ch.to_ascii_lowercase());
            last_was_dot = false;
        } else if !last_was_dot {
            local.push('.');
            last_was_dot = true;
        }
    }
    let local = local.trim_matches('.').to_string();
    format!("{local}@example.com")
}

/// Build purchase timestamps (ascending) for one customer-brand relationship.
fn schedule(
    profile: Profile,
    gap_days: f64,
    rng: &mut StdRng,
    now: i64,
    horizon_start: i64,
) -> Vec<i64> {
    let mut stamps: Vec<i64> = Vec::new();
    match profile {
        Profile::Lapsing => {
            // Stopped buying 1.8–2.35x their usual gap ago: overdue by the +25% margin.
            let factor: f64 = rng.gen_range(1.8..2.35);
            let mut t = now - (gap_days * factor) as i64 * DAY - rng.gen_range(0..(DAY / 4));
            let count = rng.gen_range(4..=7);
            for _ in 0..count {
                if t < horizon_start {
                    break;
                }
                stamps.push(t);
                let jitter: f64 = rng.gen_range(0.85..1.15);
                t -= (gap_days * jitter) as i64 * DAY;
            }
        }
        Profile::Dormant => {
            let t = now - rng.gen_range(70..=150) * DAY - rng.gen_range(0..(DAY / 2));
            if t >= horizon_start {
                stamps.push(t);
            }
        }
        _ => {
            let count: i64 = match profile {
                Profile::Loyal => rng.gen_range(6..=13),
                Profile::Regular => rng.gen_range(4..=8),
                Profile::New => rng.gen_range(1..=2),
                _ => 1,
            };
            let mut t = now - rng.gen_range(0..=3) * DAY - rng.gen_range(0..DAY);
            for _ in 0..count {
                if t < horizon_start {
                    break;
                }
                stamps.push(t);
                let jitter: f64 = rng.gen_range(0.85..1.15);
                t -= (gap_days * jitter) as i64 * DAY;
            }
        }
    }
    stamps.sort_unstable();
    stamps
}

fn gap_for(profile: Profile, rng: &mut StdRng) -> f64 {
    match profile {
        Profile::Loyal => rng.gen_range(7.0..13.0),
        Profile::Regular => rng.gen_range(18.0..32.0),
        Profile::Lapsing => rng.gen_range(14.0..28.0),
        Profile::New => rng.gen_range(10.0..30.0),
        Profile::Dormant => 30.0,
    }
}

fn pick_profile(rng: &mut StdRng) -> Profile {
    let roll: f64 = rng.gen_range(0.0..1.0);
    if roll < 0.22 {
        Profile::Loyal
    } else if roll < 0.52 {
        Profile::Regular
    } else if roll < 0.76 {
        Profile::Lapsing
    } else if roll < 0.86 {
        Profile::New
    } else {
        Profile::Dormant
    }
}

pub async fn seed_if_empty(pool: &SqlitePool, cfg: &Config) -> anyhow::Result<bool> {
    let brands: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM brands")
        .fetch_one(pool)
        .await?;
    if brands > 0 {
        return Ok(false);
    }
    seed(pool, cfg).await?;
    Ok(true)
}

pub async fn seed(pool: &SqlitePool, cfg: &Config) -> anyhow::Result<()> {
    let now = now_ts();
    let horizon_start = now - 180 * DAY;
    let mut rng = StdRng::seed_from_u64(0x5A4E_4348_5159);
    let hash = auth::hash_password(DEMO_PASSWORD)?;

    // --- Brands, rules, budgets, products -----------------------------------
    let mut brand_ids: Vec<i64> = Vec::new();
    let mut products_by_brand: HashMap<i64, Vec<(i64, i64)>> = HashMap::new();

    for b in BRANDS {
        let brand_id: i64 = sqlx::query_scalar(
            "INSERT INTO brands (name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(b.name)
        .bind(b.slug)
        .bind(b.email)
        .bind(&hash)
        .bind(auth::random_token("sk_live_", 36))
        .bind(b.winback_paise)
        .bind(b.expiry_days)
        .bind(now - 200 * DAY)
        .fetch_one(pool)
        .await?;

        sqlx::query(
            "INSERT INTO reward_rules (brand_id, kind, value, updated_at) VALUES (?, ?, ?, ?)",
        )
        .bind(brand_id)
        .bind(b.rule_kind)
        .bind(b.rule_value)
        .bind(now - 200 * DAY)
        .execute(pool)
        .await?;

        for delta in -7..=0 {
            sqlx::query(
                "INSERT INTO budgets (brand_id, month, budget_paise, per_customer_cap_paise) VALUES (?, ?, ?, ?)",
            )
            .bind(brand_id)
            .bind(shift_month(now, delta))
            .bind(b.budget_paise)
            .bind(b.cap_paise)
            .execute(pool)
            .await?;
        }

        let mut product_list: Vec<(i64, i64)> = Vec::new();
        for (name, price_paise) in b.products {
            let product_id: i64 = sqlx::query_scalar(
                "INSERT INTO products (brand_id, name, price_paise, active, created_at) VALUES (?, ?, ?, 1, ?) RETURNING id",
            )
            .bind(brand_id)
            .bind(*name)
            .bind(*price_paise)
            .bind(now - 200 * DAY)
            .fetch_one(pool)
            .await?;
            product_list.push((product_id, *price_paise));
        }
        products_by_brand.insert(brand_id, product_list);
        brand_ids.push(brand_id);
    }

    // --- Customers ----------------------------------------------------------
    let mut customers: Vec<i64> = Vec::new();
    for name in CUSTOMER_NAMES {
        let customer_id: i64 = sqlx::query_scalar(
            "INSERT INTO customers (name, email, password_hash, created_at) VALUES (?, ?, ?, ?) RETURNING id",
        )
        .bind(*name)
        .bind(email_for(name))
        .bind(&hash)
        .bind(now - 200 * DAY)
        .fetch_one(pool)
        .await?;
        customers.push(customer_id);
    }

    // --- Purchase histories -------------------------------------------------
    // (customer_id, brand_id, profile, last_purchase_ts)
    let mut relationships: Vec<(i64, i64, Profile, i64)> = Vec::new();
    let mut purchase_count = 0usize;

    for (cust_index, &customer_id) in customers.iter().enumerate() {
        for (brand_index, &brand_id) in brand_ids.iter().enumerate() {
            let profile = if cust_index == 0 {
                match brand_index {
                    0 => Profile::Loyal,
                    1 => Profile::Lapsing,
                    _ => Profile::Regular,
                }
            } else {
                pick_profile(&mut rng)
            };

            let gap = gap_for(profile, &mut rng);
            let stamps = schedule(profile, gap, &mut rng, now, horizon_start);
            let products = &products_by_brand[&brand_id];

            for &ts in &stamps {
                let (product_id, _price) =
                    products.choose(&mut rng).copied().unwrap_or(products[0]);
                rewards::log_purchase(pool, cfg, brand_id, customer_id, product_id, ts).await?;
                purchase_count += 1;
            }
            if let Some(&last) = stamps.last() {
                relationships.push((customer_id, brand_id, profile, last));
            }
        }
    }

    // --- A few credit redemptions --------------------------------------------
    let mut redemption_count = 0usize;
    for &(customer_id, brand_id, profile, last_purchase) in &relationships {
        let is_featured_coffee = customer_id == customers[0] && brand_id == brand_ids[0];
        let eligible = matches!(profile, Profile::Loyal | Profile::Regular)
            && confirmed_recent(last_purchase, now);
        if !eligible {
            continue;
        }
        let roll: f64 = rng.gen_range(0.0..1.0);
        if !is_featured_coffee && roll > 0.5 {
            continue;
        }

        let balance: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(amount_paise), 0) FROM ledger WHERE customer_id = ? AND brand_id = ?",
        )
        .bind(customer_id)
        .bind(brand_id)
        .fetch_one(pool)
        .await?;
        if balance < 8_000 {
            continue;
        }

        let products = &products_by_brand[&brand_id];
        let (product_id, price_paise) = products.choose(&mut rng).copied().unwrap_or(products[0]);
        let mut credits = (balance / 2) / 100 * 100;
        credits = credits.min(price_paise);
        if credits < 100 {
            continue;
        }

        let redeem_at = (last_purchase + 3_600).max(now - rng.gen_range(3_600..(4 * DAY)));
        if redeem_at >= now || redeem_at <= last_purchase {
            continue;
        }

        let redeemed = rewards::redeem(
            pool,
            cfg,
            customer_id,
            brand_id,
            product_id,
            credits,
            redeem_at,
        )
        .await;
        match redeemed {
            Ok(_) => redemption_count += 1,
            Err(err) => tracing::warn!(?err, "seed redemption skipped"),
        }
    }

    // --- Expiry then the first real win-back run ----------------------------
    let expired_entries = expiry::expire_due(pool, now).await?;

    let model = GapRuleModel::new(cfg.churn_margin_pct);
    let summary = winback::run_winback_check(pool, cfg, &model, now).await?;

    let ledger_entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ledger")
        .fetch_one(pool)
        .await?;
    let fees_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM platform_fees")
        .fetch_one(pool)
        .await?;

    let month = month_key(now);
    tracing::info!(
        brands = BRANDS.len(),
        customers = customers.len(),
        purchases = purchase_count,
        redemptions = redemption_count,
        ledger_entries,
        fees_count,
        expired_entries,
        month = %month,
        winbacks = summary.issued,
        overdue = summary.overdue,
        "seeded demo data"
    );
    println!(
        "Seeded {} brands, {} customers, {} purchases ({} redemptions), {} ledger entries, {} fee records.",
        BRANDS.len(),
        customers.len(),
        purchase_count,
        redemption_count,
        ledger_entries,
        fees_count
    );
    println!(
        "Win-back run: {} customer-brand pairs overdue, {} reward(s) issued, {} skipped (budget: {} · cap: {}), {} expiry entries written.",
        summary.overdue, summary.issued, summary.skipped_budget + summary.skipped_cap + summary.skipped_other, summary.skipped_budget, summary.skipped_cap, expired_entries
    );
    println!("Demo logins — every account's password is `{DEMO_PASSWORD}`:");
    for b in BRANDS {
        println!("  Brand   {}  ({})", b.email, b.name);
    }
    println!("  Customer meera.nair@example.com  (featured: balances + win-back)");
    println!("  Customer aarav.sharma@example.com (regular buyer)");
    Ok(())
}

fn confirmed_recent(last_purchase: i64, now: i64) -> bool {
    last_purchase > now - 40 * DAY
}
