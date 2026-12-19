//! Demo data: three brands, about fifty customers, five retail shops with
//! attributed sales and commissions, six months of purchases with rewards,
//! fees, some credit redemptions, expiry runs, recorded retailer payouts, and
//! — after the seeded history is in place — a real win-back check so the
//! dashboards look alive on day one.
//!
//! Seeding is deterministic (fixed RNG seed). All demo accounts use the password
//! `demo1234`. The featured customer `meera.nair@example.com` is a loyal coffee
//! buyer (with a healthy balance to redeem), lapsing with the skincare brand
//! (so she has a win-back reward waiting), and a regular spice buyer. The
//! featured retailer `hello@greenleafgrocers.in` is linked to two brands with
//! sales, a monthly bonus and a recorded payout.

use std::collections::HashMap;

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use sqlx::SqlitePool;

use crate::auth;
use crate::churn::GapRuleModel;
use crate::config::Config;
use crate::expiry;
use crate::money::format_paise;
use crate::retailers::{self, RetailerError, RetailerTerms};
use crate::rewards;
use crate::timeutil::{month_key, now_ts, shift_month, DAY};
use crate::winback;

pub const DEMO_PASSWORD: &str = "demo1234";

struct RetailerSeed {
    name: &'static str,
    email: &'static str,
    phone: &'static str,
    city: &'static str,
}

const RETAILERS: &[RetailerSeed] = &[
    RetailerSeed {
        name: "Greenleaf Grocers",
        email: "hello@greenleafgrocers.in",
        phone: "+91 80 4123 7788",
        city: "Bengaluru",
    },
    RetailerSeed {
        name: "Sundaram Provisions",
        email: "hello@sundaramprovisions.in",
        phone: "+91 44 2841 5520",
        city: "Chennai",
    },
    RetailerSeed {
        name: "Cauvery Naturals",
        email: "hello@cauverynaturals.in",
        phone: "+91 821 244 1180",
        city: "Mysuru",
    },
    RetailerSeed {
        name: "The Spice Shelf",
        email: "hello@thespiceshelf.in",
        phone: "+91 484 235 6612",
        city: "Kochi",
    },
    RetailerSeed {
        name: "Lotus Apothecary",
        email: "hello@lotusapothecary.in",
        phone: "+91 20 2614 9033",
        city: "Pune",
    },
];

struct LinkSeed {
    retailer_email: &'static str,
    /// Index into `BRANDS`.
    brand: usize,
    kind: &'static str,
    value: i64,
    bonus_threshold_paise: i64,
    bonus_paise: i64,
}

const RETAILER_LINKS: &[LinkSeed] = &[
    LinkSeed {
        retailer_email: "hello@greenleafgrocers.in",
        brand: 0,
        kind: "percent",
        value: 300,
        bonus_threshold_paise: 800_000,
        bonus_paise: 50_000,
    },
    LinkSeed {
        retailer_email: "hello@greenleafgrocers.in",
        brand: 2,
        kind: "percent",
        value: 500,
        bonus_threshold_paise: 200_000,
        bonus_paise: 40_000,
    },
    LinkSeed {
        retailer_email: "hello@sundaramprovisions.in",
        brand: 0,
        kind: "fixed",
        value: 2_500,
        bonus_threshold_paise: 0,
        bonus_paise: 0,
    },
    LinkSeed {
        retailer_email: "hello@sundaramprovisions.in",
        brand: 2,
        kind: "percent",
        value: 400,
        bonus_threshold_paise: 150_000,
        bonus_paise: 25_000,
    },
    LinkSeed {
        retailer_email: "hello@cauverynaturals.in",
        brand: 1,
        kind: "percent",
        value: 1200,
        bonus_threshold_paise: 1_000_000,
        bonus_paise: 75_000,
    },
    LinkSeed {
        retailer_email: "hello@cauverynaturals.in",
        brand: 2,
        kind: "fixed",
        value: 2_000,
        bonus_threshold_paise: 0,
        bonus_paise: 0,
    },
    LinkSeed {
        retailer_email: "hello@thespiceshelf.in",
        brand: 2,
        kind: "percent",
        value: 600,
        bonus_threshold_paise: 150_000,
        bonus_paise: 40_000,
    },
    LinkSeed {
        retailer_email: "hello@lotusapothecary.in",
        brand: 1,
        kind: "fixed",
        value: 4_000,
        bonus_threshold_paise: 0,
        bonus_paise: 0,
    },
];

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
        let api_key_plain = auth::random_token("sk_brand_", 48);
        let api_key_hash = auth::hash_api_key(&api_key_plain);
        let api_key_prefix = auth::key_display_prefix(&api_key_plain);
        let brand_id: i64 = sqlx::query_scalar(
            "INSERT INTO brands (name, slug, email, password_hash, api_key, winback_paise, credit_expiry_days, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(b.name)
        .bind(b.slug)
        .bind(b.email)
        .bind(&hash)
        .bind(format!("hashed:{api_key_hash}"))
        .bind(b.winback_paise)
        .bind(b.expiry_days)
        .bind(now - 200 * DAY)
        .fetch_one(pool)
        .await?;
        sqlx::query(
            "INSERT INTO api_keys (principal_kind, principal_id, label, key_prefix, key_hash, created_at)
             VALUES ('brand', ?, 'seed', ?, ?, ?)",
        )
        .bind(brand_id)
        .bind(&api_key_prefix)
        .bind(&api_key_hash)
        .bind(now - 200 * DAY)
        .execute(pool)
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

    // --- Retailers, links and a pending invitation -------------------------
    let mut retailer_ids_by_email: HashMap<&'static str, i64> = HashMap::new();
    let mut active_links_by_brand: HashMap<i64, Vec<i64>> = HashMap::new();
    for r in RETAILERS {
        let retailer_id: i64 = sqlx::query_scalar(
            "INSERT INTO retailers (name, email, phone, city, password_hash, created_at)
             VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(r.name)
        .bind(r.email)
        .bind(r.phone)
        .bind(r.city)
        .bind(&hash)
        .bind(now - 190 * DAY)
        .fetch_one(pool)
        .await?;
        auth::create_api_key(pool, "retailer", retailer_id, "seed").await?;
        retailer_ids_by_email.insert(r.email, retailer_id);
    }
    for link in RETAILER_LINKS {
        let terms = RetailerTerms {
            kind: link.kind.to_string(),
            value: link.value,
            bonus_threshold_paise: link.bonus_threshold_paise,
            bonus_paise: link.bonus_paise,
        };
        let brand_id = brand_ids[link.brand];
        retailers::invite_retailer(pool, brand_id, link.retailer_email, &terms, now - 190 * DAY)
            .await?;
        let retailer_id = *retailer_ids_by_email
            .get(link.retailer_email)
            .expect("seeded retailer exists");
        active_links_by_brand
            .entry(brand_id)
            .or_default()
            .push(retailer_id);
    }
    // One invitation waiting for a shop that hasn't signed up yet.
    let pending_terms = RetailerTerms {
        kind: "percent".to_string(),
        value: 300,
        bonus_threshold_paise: 2_000_000,
        bonus_paise: 50_000,
    };
    retailers::invite_retailer(
        pool,
        brand_ids[0],
        "hello@harbourharvest.in",
        &pending_terms,
        now - 2 * DAY,
    )
    .await?;

    // --- Customers ----------------------------------------------------------
    let mut customers: Vec<i64> = Vec::new();
    let mut customer_emails: Vec<String> = Vec::new();
    for name in CUSTOMER_NAMES {
        let email = email_for(name);
        let customer_id: i64 = sqlx::query_scalar(
            "INSERT INTO customers (name, email, password_hash, created_at) VALUES (?, ?, ?, ?) RETURNING id",
        )
        .bind(*name)
        .bind(&email)
        .bind(&hash)
        .bind(now - 200 * DAY)
        .fetch_one(pool)
        .await?;
        customers.push(customer_id);
        customer_emails.push(email);
    }

    // --- Purchase histories -------------------------------------------------
    // (customer_id, brand_id, profile, last_purchase_ts)
    let mut relationships: Vec<(i64, i64, Profile, i64)> = Vec::new();
    let mut purchase_count = 0usize;
    let mut attributed_purchases = 0usize;
    let mut retailer_rng = StdRng::seed_from_u64(0x5A4E_4348_5254_4C53);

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
                let attributed_to = active_links_by_brand.get(&brand_id).and_then(|links| {
                    if !links.is_empty() && retailer_rng.gen_range(0.0..1.0) < 0.35 {
                        links.choose(&mut retailer_rng).copied()
                    } else {
                        None
                    }
                });
                if let Some(retailer_id) = attributed_to {
                    retailers::log_sale(
                        pool,
                        cfg,
                        retailer_id,
                        brand_id,
                        product_id,
                        &customer_emails[cust_index],
                        ts,
                    )
                    .await?;
                    attributed_purchases += 1;
                } else {
                    rewards::log_purchase(pool, cfg, brand_id, customer_id, product_id, ts).await?;
                }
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

    // --- Retailer payouts and one paused link -------------------------------
    let mut payouts_count = 0usize;
    for (brand_index, retailer_email, reference, note) in [
        (
            0usize,
            "hello@greenleafgrocers.in",
            "NEFT/SEED/GF-001",
            "Monthly commission settlement",
        ),
        (
            2usize,
            "hello@sundaramprovisions.in",
            "UPI/SEED/SP-001",
            "Spice season settlement",
        ),
    ] {
        let retailer_id = retailer_ids_by_email[retailer_email];
        match retailers::record_payout(
            pool,
            brand_ids[brand_index],
            retailer_id,
            reference,
            note,
            now,
        )
        .await
        {
            Ok(_) => payouts_count += 1,
            Err(RetailerError::NothingOwed) => {}
            Err(err) => return Err(err.into()),
        }
    }
    let paused_link: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM brand_retailers WHERE brand_id = ? AND invited_email = ?",
    )
    .bind(brand_ids[2])
    .bind("hello@cauverynaturals.in")
    .fetch_optional(pool)
    .await?;
    if let Some(link_id) = paused_link {
        retailers::set_paused(pool, brand_ids[2], link_id, true, now).await?;
    }

    let ledger_entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ledger")
        .fetch_one(pool)
        .await?;
    let fees_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM platform_fees")
        .fetch_one(pool)
        .await?;
    let linked_links: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM brand_retailers WHERE retailer_id IS NOT NULL")
            .fetch_one(pool)
            .await?;
    let pending_invites: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM brand_retailers WHERE retailer_id IS NULL")
            .fetch_one(pool)
            .await?;
    let (retailer_earnings_count, retailer_owed, retailer_paid): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*),
                COALESCE(SUM(CASE WHEN status = 'owed' THEN amount_paise ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN status = 'paid' THEN amount_paise ELSE 0 END), 0)
         FROM retailer_earnings",
    )
    .fetch_one(pool)
    .await?;

    let month = month_key(now);
    tracing::info!(
        brands = BRANDS.len(),
        customers = customers.len(),
        retailers = RETAILERS.len(),
        purchases = purchase_count,
        attributed_purchases,
        redemptions = redemption_count,
        ledger_entries,
        fees_count,
        retailer_earnings = retailer_earnings_count,
        retailer_payouts = payouts_count,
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
    println!(
        "Retailer channel: {} retailers, {} linked programme links ({} invitation pending), {} attributed purchases.",
        RETAILERS.len(),
        linked_links,
        pending_invites,
        attributed_purchases
    );
    println!(
        "Retailer earnings: {} entries — {} owed · {} paid across {} recorded payout(s).",
        retailer_earnings_count,
        format_paise(retailer_owed),
        format_paise(retailer_paid),
        payouts_count
    );
    println!("Demo logins — every account's password is `{DEMO_PASSWORD}`:");
    for b in BRANDS {
        println!("  Brand   {}  ({})", b.email, b.name);
    }
    for (i, r) in RETAILERS.iter().enumerate() {
        if i == 0 {
            println!("  Retailer {}  ({}, featured)", r.email, r.name);
        } else {
            println!("  Retailer {}  ({})", r.email, r.name);
        }
    }
    println!("  Customer meera.nair@example.com  (featured: balances + win-back)");
    println!("  Customer aarav.sharma@example.com (regular buyer)");
    println!("API keys are stored only as SHA-256 hashes. Sign in to the brand dashboard or the JSON API to rotate or create a key; the plaintext is shown once.");
    Ok(())
}

fn confirmed_recent(last_purchase: i64, now: i64) -> bool {
    last_purchase > now - 40 * DAY
}
