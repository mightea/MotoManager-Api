use serde::{Deserialize, Serialize};
use sqlx::FromRow;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct User {
    pub id: i64,
    pub email: String,
    pub username: String,
    pub name: String,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
    /// Last iOS app version/build seen on an authorized request (from the
    /// X-App-Version / X-App-Build headers); NULL for webapp-only users.
    pub app_version: Option<String>,
    pub app_build: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicUser {
    pub id: i64,
    pub email: String,
    pub username: String,
    pub name: String,
    pub role: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
    pub app_version: Option<String>,
    pub app_build: Option<i64>,
}

impl From<User> for PublicUser {
    fn from(u: User) -> Self {
        PublicUser {
            id: u.id,
            email: u.email,
            username: u.username,
            name: u.name,
            role: u.role,
            created_at: u.created_at,
            updated_at: u.updated_at,
            last_login_at: u.last_login_at,
            app_version: u.app_version,
            app_build: u.app_build,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Session {
    pub id: i64,
    pub token: String,
    pub user_id: i64,
    pub expires_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Motorcycle {
    pub id: i64,
    pub make: String,
    pub model: String,
    #[serde(rename = "fabricationDate")]
    #[sqlx(rename = "modelYear")]
    pub model_year: Option<String>,
    pub user_id: i64,
    pub vin: Option<String>,
    pub engine_number: Option<String>,
    pub vehicle_nr: Option<String>,
    pub number_plate: Option<String>,
    pub image: Option<String>,
    pub is_veteran: bool,
    pub has_sidecar: bool,
    /// Further, unidentified previous owners exist beyond the recorded ones —
    /// the ownership history is incomplete (see migration 032).
    pub has_unknown_owners: bool,
    pub first_registration: Option<String>,
    pub initial_odo: i64,
    pub manual_odo: Option<i64>,
    pub purchase_date: Option<String>,
    pub purchase_price: Option<f64>,
    pub normalized_purchase_price: Option<f64>,
    pub currency_code: Option<String>,
    pub fuel_tank_size: Option<f64>,
    pub series_id: Option<i64>,
    /// Per-wheel brake type ("disc"/"drum"); None = unconfigured. Drives the
    /// brake options shown in the maintenance UI (see migration 038).
    pub front_brake_type: Option<String>,
    pub rear_brake_type: Option<String>,
    pub sidecar_brake_type: Option<String>,
    /// Drivetrain ("chain"/"shaft"); None = unconfigured. Filters chain- vs
    /// shaft-drive maintenance options (see migration 039).
    pub drive_type: Option<String>,
    /// Lifecycle status: "active" | "sold" (see migrations 040-042).
    pub status: String,
    /// Sale details, populated when status == "sold".
    pub sold_date: Option<String>,
    pub sale_price: Option<f64>,
    pub normalized_sale_price: Option<f64>,
    pub sale_currency_code: Option<String>,
    pub buyer_name: Option<String>,
    /// Odometer at the sale (migration 059); None when unknown.
    pub sale_odo: Option<i64>,
    /// Unit the instrument counts in: "km" | "mi" (migration 070). Stored
    /// distances are kilometres either way.
    pub odometer_unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct MotorcycleWithStats {
    pub id: i64,
    pub make: String,
    pub model: String,
    #[serde(rename = "fabricationDate")]
    #[sqlx(rename = "modelYear")]
    pub model_year: Option<String>,
    pub user_id: i64,
    pub vin: Option<String>,
    pub engine_number: Option<String>,
    pub vehicle_nr: Option<String>,
    pub number_plate: Option<String>,
    pub image: Option<String>,
    pub is_veteran: bool,
    pub has_sidecar: bool,
    /// See `Motorcycle::has_unknown_owners` (migration 032).
    pub has_unknown_owners: bool,
    pub first_registration: Option<String>,
    pub initial_odo: i64,
    pub manual_odo: Option<i64>,
    pub purchase_date: Option<String>,
    pub purchase_price: Option<f64>,
    pub normalized_purchase_price: Option<f64>,
    pub currency_code: Option<String>,
    pub fuel_tank_size: Option<f64>,
    pub series_id: Option<i64>,
    pub front_brake_type: Option<String>,
    pub rear_brake_type: Option<String>,
    pub sidecar_brake_type: Option<String>,
    pub drive_type: Option<String>,
    pub status: String,
    pub sold_date: Option<String>,
    pub sale_price: Option<f64>,
    pub normalized_sale_price: Option<f64>,
    pub sale_currency_code: Option<String>,
    pub buyer_name: Option<String>,
    pub sale_odo: Option<i64>,
    /// See `Motorcycle::odometer_unit` (migration 070).
    pub odometer_unit: String,
    pub open_issues: i64,
    pub maintenance_count: i64,
    pub latest_odo: Option<i64>,
}

/// The instrument was replaced or rolled over (migration 065). Readings are
/// raw instrument values; `readingBefore - readingAfter` is the distance this
/// change adds to every later reading.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct OdometerChange {
    pub id: i64,
    pub motorcycle_id: i64,
    pub date: String,
    pub reading_before: i64,
    pub reading_after: i64,
    /// "replacement" | "rollover".
    pub kind: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct MaintenanceRecord {
    pub id: i64,
    pub date: String,
    pub odo: i64,
    pub motorcycle_id: i64,
    pub cost: Option<f64>,
    pub normalized_cost: Option<f64>,
    pub currency: Option<String>,
    pub description: Option<String>,
    /// Formatted twin of `description` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub description_markup: Option<String>,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub record_type: String,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub tire_position: Option<String>,
    pub tire_size: Option<String>,
    pub dot_code: Option<String>,
    pub battery_type: Option<String>,
    pub fluid_type: Option<String>,
    pub viscosity: Option<String>,
    pub oil_type: Option<String>,
    pub location_id: Option<i64>,
    pub fuel_type: Option<String>,
    pub fuel_amount: Option<f64>,
    pub price_per_unit: Option<f64>,
    pub fuel_consumption: Option<f64>,
    pub trip_distance: Option<f64>,
    pub fuel_additive_added: bool,
    pub lead_substitute_added: bool,
    /// Fuel only: the tank was filled up (migration 060). Consumption runs
    /// full tank to full tank.
    pub full_tank: bool,
    pub parent_id: Option<i64>,
    /// Normalized (CHF) value of the parts booked against this record, derived
    /// from its live `partConsumptions`. Server-maintained — clients read it
    /// but never send it. See migration 046.
    pub parts_cost: Option<f64>,
    // Sync metadata (see migration 011).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Issue {
    pub id: i64,
    pub motorcycle_id: i64,
    pub odo: i64,
    pub title: String,
    pub description: Option<String>,
    /// Formatted twin of `description` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub description_markup: Option<String>,
    pub priority: String,
    pub status: String,
    pub date: String,
    // Sync metadata (see migration 011).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "snake_case")]
pub enum LocationType {
    Storage,
    MaintenanceShop,
    FuelStation,
    Inspection,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Location {
    pub id: i64,
    pub name: String,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub location_type: LocationType,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// ISO 3166-1 alpha-2, uppercase (migration 056). Client-maintained via
    /// reverse geocoding; NULL when unknown.
    pub country_code: Option<String>,
    pub user_id: i64,
    pub created_at: String,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct LocationRecord {
    pub id: i64,
    pub motorcycle_id: i64,
    pub location_id: i64,
    pub odometer: Option<i64>,
    pub date: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct TorqueSpec {
    pub id: i64,
    pub motorcycle_id: i64,
    pub category: String,
    pub name: String,
    pub torque: f64,
    pub torque_end: Option<f64>,
    pub variation: Option<f64>,
    pub tool_size: Option<String>,
    pub description: Option<String>,
    /// Formatted twin of `description` (see migration 054). Plain `description`
    /// is what older clients read; this is only valid while it strips to it.
    pub description_markup: Option<String>,
    /// Values from an uncertain source; flagged for review (see migration 031).
    pub unverified: bool,
    pub created_at: String,
    // Sync metadata (see migration 011).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

/// Free-form Title/Value detail per motorcycle (e.g. spark plug brand/model).
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct MotorcycleDetail {
    pub id: i64,
    pub motorcycle_id: i64,
    pub title: String,
    pub value: String,
    pub created_at: String,
    // Sync metadata (see migration 044).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct TirePressure {
    pub id: i64,
    pub motorcycle_id: i64,
    // One optional front/rear pair per riding configuration — solo, with
    // passenger, offroad (migrations 027/029); at least one pair is present.
    // The sidecar wheel is a third tire position with its own optional value
    // per configuration (migration 028) — sidecarBar is its solo value.
    pub front_bar: Option<f64>,
    pub rear_bar: Option<f64>,
    pub front_passenger_bar: Option<f64>,
    pub rear_passenger_bar: Option<f64>,
    pub front_offroad_bar: Option<f64>,
    pub rear_offroad_bar: Option<f64>,
    pub sidecar_bar: Option<f64>,
    pub sidecar_passenger_bar: Option<f64>,
    pub sidecar_offroad_bar: Option<f64>,
    pub preferred_unit: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct UserSettings {
    pub id: i64,
    pub user_id: i64,
    pub tire_interval: i64,
    pub battery_lithium_interval: i64,
    pub battery_default_interval: i64,
    pub engine_oil_interval: i64,
    pub gearbox_oil_interval: i64,
    pub final_drive_oil_interval: i64,
    pub final_drive_gearbox_oil_interval: i64,
    pub fork_oil_interval: i64,
    pub brake_fluid_interval: i64,
    pub coolant_interval: i64,
    pub chain_interval: i64,
    pub tire_km_interval: Option<i64>,
    pub engine_oil_km_interval: Option<i64>,
    pub gearbox_oil_km_interval: Option<i64>,
    pub final_drive_oil_km_interval: Option<i64>,
    pub final_drive_gearbox_oil_km_interval: Option<i64>,
    pub fork_oil_km_interval: Option<i64>,
    pub brake_fluid_km_interval: Option<i64>,
    pub coolant_km_interval: Option<i64>,
    pub chain_km_interval: Option<i64>,
    /// Minimum km a bike should be ridden per year; the overview card warns below it.
    pub min_km_per_year: i64,
    pub updated_at: Option<String>,
}

/// Single-row table (id = 1): minimum iOS app build numbers. Builds at or
/// below `soft_upgrade_build` get an update reminder; builds below
/// `hard_upgrade_build` are out of support and must update.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct AppUpgradeSettings {
    pub id: i64,
    pub soft_upgrade_build: i64,
    pub hard_upgrade_build: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct CurrencySetting {
    pub id: i64,
    pub code: String,
    pub symbol: String,
    pub label: Option<String>,
    pub conversion_factor: f64,
    pub created_at: String,
    /// When `conversion_factor` was last fetched or edited (RFC 3339). Null when
    /// unknown, e.g. a currency created while the rate source was unreachable.
    #[sqlx(default)]
    pub rate_updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Document {
    pub id: i64,
    pub title: String,
    pub file_path: String,
    pub preview_path: Option<String>,
    pub uploaded_by: Option<String>,
    pub owner_id: Option<i64>,
    pub is_private: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Kind of document (see `handlers::documents::DOC_TYPES`); NULL = unset.
    #[sqlx(default)]
    pub doc_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PreviousOwner {
    pub id: i64,
    pub motorcycle_id: i64,
    pub name: String,
    pub surname: String,
    pub purchase_date: Option<String>,
    pub sort_order: i64,
    pub address: Option<String>,
    pub city: Option<String>,
    pub postcode: Option<String>,
    pub country: Option<String>,
    pub phone_number: Option<String>,
    pub email: Option<String>,
    pub comments: Option<String>,
    /// Formatted twin of `comments` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub comments_markup: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Authenticator {
    pub id: String,
    pub user_id: i64,
    pub public_key: Vec<u8>,
    pub counter: i64,
    pub device_type: String,
    pub backed_up: bool,
    pub transports: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Challenge {
    pub id: String,
    pub user_id: Option<i64>,
    pub challenge: String,
    pub expires_at: String,
    pub created_at: String,
}

/// Model-catalog node (migrations 012/015). Hierarchical, realoem-style:
/// Familie (root) -> Serie -> Modell, max depth 3. Global seed rows have
/// `user_id` NULL; user-created custom entries carry the creator's id.
/// Parts and motorcycles may link to a node at ANY level — compatibility
/// matching walks the tree (ancestor-or-self in either direction).
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct ModelSeries {
    pub id: i64,
    pub name: String,
    pub manufacturer: String,
    pub parent_id: Option<i64>,
    /// Comma-separated BMW type codes (Baumuster, VIN chars 4-7) for VIN
    /// decoding, e.g. "0502,0503,0513".
    pub type_codes: Option<String>,
    /// Comma-separated frame-number ranges ("start-end") for pre-1981 bikes
    /// without a 17-char VIN, e.g. "550001-563515,630001-649037".
    pub frame_ranges: Option<String>,
    pub user_id: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct StorageLocation {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    /// Physical place (garage/workshop from the `locations` entity); only set
    /// on root-level entries — children inherit it from the tree root.
    pub location_id: Option<i64>,
    pub created_at: String,
    // Sync metadata (see migration 012).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Part {
    pub id: i64,
    pub user_id: i64,
    pub part_number: String,
    pub name: String,
    pub manufacturer: String,
    pub description: Option<String>,
    /// Formatted twin of `description` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub description_markup: Option<String>,
    pub is_public: bool,
    pub image: Option<String>,
    /// BMW part number this (aftermarket) part corresponds to (migration 053).
    pub oem_part_number: Option<String>,
    pub created_at: String,
    // Sync metadata (see migration 012).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

/// Owner-facing part representation: catalog row plus fitment and the derived
/// inventory numbers (on-hand is never stored, always SUM(stock) - SUM(consumed)).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartWithMeta {
    #[serde(flatten)]
    pub part: Part,
    pub series_ids: Vec<i64>,
    pub on_hand: i64,
    pub stock_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PartStock {
    pub id: i64,
    pub part_id: i64,
    pub quantity: i64,
    pub price: Option<f64>,
    pub currency: Option<String>,
    pub normalized_price: Option<f64>,
    pub purchase_date: Option<String>,
    pub storage_location_id: Option<i64>,
    pub notes: Option<String>,
    /// Formatted twin of `notes` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub notes_markup: Option<String>,
    /// Used/salvaged piece (e.g. pulled from a donor motorcycle).
    pub is_used: bool,
    pub created_at: String,
    // Sync metadata (see migration 012).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PartConsumption {
    pub id: i64,
    pub part_id: i64,
    pub maintenance_record_id: Option<i64>,
    pub quantity: i64,
    pub date: String,
    pub notes: Option<String>,
    pub created_at: String,
    // Sync metadata (see migration 012).
    pub client_id: Option<String>,
    pub updated_at: Option<String>,
    pub deleted_at: Option<String>,
}

/// A consumption plus the repair it was booked against, so a client can link
/// straight to that maintenance record and name the motorcycle without walking
/// `/motorcycles/{id}/maintenance` for every entry.
///
/// Every added field is optional and NULL for a manual consumption that is not
/// tied to a record (or whose record has since been deleted), so the payload
/// stays a strict superset of [`PartConsumption`].
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PartConsumptionWithContext {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub consumption: PartConsumption,
    pub motorcycle_id: Option<i64>,
    pub maintenance_date: Option<String>,
    pub maintenance_type: Option<String>,
    pub motorcycle_make: Option<String>,
    pub motorcycle_model: Option<String>,
}

/// Community-browse projection of another user's part. Catalog data is
/// always visible; availability and stock detail (prices, purchase dates,
/// storage locations) appear ONLY when the owner marked the part public —
/// private parts keep those fields None (whitelist, not a filter).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicPart {
    pub id: i64,
    pub part_number: String,
    pub name: String,
    pub manufacturer: String,
    pub description: Option<String>,
    pub description_markup: Option<String>,
    pub image: Option<String>,
    pub oem_part_number: Option<String>,
    pub series_ids: Vec<i64>,
    pub owner_name: String,
    pub is_public: bool,
    pub has_stock: Option<bool>,
    pub total_quantity: Option<i64>,
    pub stocks: Option<Vec<PublicStock>>,
}

/// A stock entry of a publicly shared part, as visible to other users.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicStock {
    pub quantity: i64,
    pub price: Option<f64>,
    pub currency: Option<String>,
    pub purchase_date: Option<String>,
    /// Readable "Garage › Regal A" path in the owner's location hierarchy.
    pub storage_location: Option<String>,
    /// Used/salvaged piece — condition matters to potential takers.
    pub is_used: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Expense {
    pub id: i64,
    pub user_id: i64,
    pub date: String,
    pub amount: f64,
    pub currency: String,
    pub category: String,
    pub description: Option<String>,
    /// Formatted twin of `description` (migration 055): same text with **bold**,
    /// *italic* and [red]/[yellow]/[blue] tags; NULL when unformatted.
    pub description_markup: Option<String>,
    pub interval_months: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

/// One backup attempt. Written when a run starts (status `running`) and updated
/// on completion. Serialized to admins in the webapp backup monitor.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct BackupRecord {
    pub id: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub trigger: String,
    pub size_bytes: Option<i64>,
    pub file_path: Option<String>,
    pub error: Option<String>,
    /// App versions in effect when the backup was taken (also written to the
    /// archive's manifest.json). Frontend may be null when not supplied.
    pub backend_version: Option<String>,
    pub frontend_version: Option<String>,
    /// Content fingerprint used to skip unchanged scheduled backups. Null on
    /// failed rows and rows from before this was introduced.
    pub content_hash: Option<String>,
}

/// Personal API token for the MCP server. The secret itself is returned once
/// at creation and never stored — only its hash (see migration 051).
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct ApiToken {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub token_prefix: String,
    /// "read" or "write" (write implies read).
    pub scope: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    /// "personal" (created under Settings) or "oauth" (granted to a client
    /// through the consent screen, see migration 052).
    pub kind: String,
    #[serde(skip_serializing)]
    pub oauth_client_id: Option<i64>,
    #[serde(skip_serializing)]
    pub refresh_token_hash: Option<String>,
    #[serde(skip_serializing)]
    pub refresh_expires_at: Option<String>,
    #[serde(skip_serializing)]
    pub previous_refresh_token_hash: Option<String>,
    /// May manage moto-monitor firmware while its user is an admin.
    pub firmware_access: bool,
}

/// A dynamically registered OAuth client (migration 052).
#[derive(Debug, Clone, FromRow)]
#[sqlx(rename_all = "camelCase")]
pub struct OauthClient {
    pub id: i64,
    pub client_id: String,
    pub client_name: String,
    /// JSON array of redirect URIs.
    pub redirect_uris: String,
    pub token_endpoint_auth_method: String,
    pub client_secret_hash: Option<String>,
    pub client_uri: Option<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

/// A pending or consumed authorization code (migration 052).
#[derive(Debug, Clone, FromRow)]
#[sqlx(rename_all = "camelCase")]
pub struct OauthAuthorizationCode {
    pub id: i64,
    pub code_hash: String,
    pub client_id: i64,
    pub user_id: i64,
    pub scope: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub resource: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub used_at: Option<String>,
    pub issued_token_id: Option<i64>,
    pub firmware_access: bool,
}

/// One MCP tool invocation, as shown in the user's audit view.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct McpAuditEntry {
    pub id: i64,
    pub token_id: i64,
    pub token_name: Option<String>,
    pub tool: String,
    pub arguments: Option<String>,
    /// "ok" | "error" | "denied"
    pub outcome: String,
    pub detail: Option<String>,
    pub created_at: String,
}

/// A moto-monitor board (migration 066). `motorcycle_id` is `None` until the
/// user assigns the board a relay reported to one of their bikes.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct BatteryMonitor {
    pub id: i64,
    #[serde(skip_serializing)]
    pub user_id: i64,
    pub motorcycle_id: Option<i64>,
    pub identifier: String,
    pub name: Option<String>,
    /// "leadAcid" | "agm" | "lifepo4".
    pub battery_type: Option<String>,
    pub firmware_version: Option<String>,
    /// The board variant, once a relay that can read it reported it.
    pub hardware: Option<i64>,
    pub firmware_reported_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// A firmware image for moto-monitor boards, without the image itself.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct BatteryFirmware {
    pub id: i64,
    /// The board variant from the monitor's device info.
    pub hardware: i64,
    pub version: String,
    pub file_name: Option<String>,
    pub size: i64,
    pub sha256: String,
    pub notes: Option<String>,
    pub created_at: String,
    /// `None` for a draft, which only admins see.
    pub published_at: Option<String>,
    /// Whether the server checked the signature against its configured key.
    pub signature_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct BatteryReading {
    pub id: i64,
    pub monitor_id: i64,
    /// UTC, "YYYY-MM-DDTHH:MM:SSZ".
    pub recorded_at: String,
    pub voltage: f64,
    pub state_of_charge: Option<i64>,
    pub temperature: Option<f64>,
    pub crank_minimum: Option<f64>,
    pub is_running: Option<bool>,
    pub is_charging: Option<bool>,
    pub is_low: Option<bool>,
    pub is_cold: Option<bool>,
    pub is_overvoltage: Option<bool>,
    pub rssi: Option<i64>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct BatteryEvent {
    pub id: i64,
    pub monitor_id: i64,
    /// "crank" | "rideStart" | "rideEnd" | "chargeStart" | "chargeEnd".
    pub kind: String,
    pub occurred_at: String,
    pub voltage: Option<f64>,
}

/// Credential of a battery-monitor relay. The secret is returned once at
/// creation; only its hash is stored.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct TelemetryToken {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    #[serde(skip_serializing)]
    pub token_hash: String,
    pub token_prefix: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
    pub revoked_at: Option<String>,
}
