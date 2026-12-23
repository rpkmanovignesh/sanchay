use sqlx::FromRow;

#[derive(Clone, Debug, FromRow)]
pub struct Brand {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub email: String,
    pub password_hash: String,
    pub api_key: String,
    pub winback_paise: i64,
    pub credit_expiry_days: i64,
    pub retailer_commission_kind: String,
    pub retailer_commission_value: i64,
    pub retailer_bonus_threshold_paise: i64,
    pub retailer_bonus_paise: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct Customer {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub phone: String,
    pub password_hash: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct Product {
    pub id: i64,
    pub brand_id: i64,
    pub name: String,
    pub price_paise: i64,
    pub active: i64,
    pub created_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct RewardRule {
    pub brand_id: i64,
    pub kind: String,
    pub value: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, FromRow)]
pub struct Budget {
    pub brand_id: i64,
    pub month: String,
    pub budget_paise: i64,
    pub per_customer_cap_paise: i64,
}

/// A retail shop that sells brands' products and earns cash rewards.
#[derive(Clone, Debug, FromRow)]
pub struct Retailer {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub phone: String,
    pub city: String,
    pub password_hash: String,
    pub created_at: i64,
}

/// A brand's programme link with one retailer (or a pending invitation).
#[derive(Clone, Debug, FromRow)]
pub struct BrandRetailer {
    pub id: i64,
    pub brand_id: i64,
    pub retailer_id: Option<i64>,
    pub invited_email: String,
    pub status: String,
    pub commission_kind: String,
    pub commission_value: i64,
    pub bonus_threshold_paise: i64,
    pub bonus_paise: i64,
    pub invited_at: i64,
    pub linked_at: Option<i64>,
    pub updated_at: i64,
}
