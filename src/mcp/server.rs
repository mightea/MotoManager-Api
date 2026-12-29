//! The MCP tool set. Every tool runs as the token's user through the same
//! handler functions the web and iOS clients use, so ownership checks and
//! business rules are shared rather than reimplemented. See `mod.rs` for the
//! security model.

use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::Utc;
use http::request::Parts;
use rmcp::{
    handler::server::{
        router::tool::ToolRouter,
        tool::{Extension, ToolCallContext},
        wrapper::Parameters,
    },
    model::{
        CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        ErrorData, Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ResultType, ServerCapabilities, ServerConfig,
    },
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_router, RoleServer, ServerHandler,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::validate::{self as v, ToolFailure};
use crate::{
    auth::{api_token::McpPrincipal, AdminUser, AuthUser},
    config::Config,
    error::AppError,
    handlers::{
        self,
        battery_firmware::{ListQuery, UpdateFirmwareRequest, PERMIT_TTL_MINUTES},
        expenses::ExpenseRequest,
        issues::{CreateIssueRequest, UpdateIssueRequest},
        maintenance::{MaintenanceFilter, MaintenanceRequest},
        motorcycles::{verify_motorcycle_ownership, FieldMap},
        parts::{
            CreatePartConsumptionRequest, CreatePartRequest, CreatePartStockRequest, PartsFilter,
        },
        previous_owners::{
            CreatePreviousOwnerRequest, ReorderPreviousOwnersRequest, UpdatePreviousOwnerRequest,
        },
        torque_specs::TorqueFilter,
    },
    models::Motorcycle,
};

const SERVER_INSTRUCTIONS: &str = "MotoManager is a motorcycle fleet manager (maintenance log, \
fuel stops, issues, parts inventory, recurring expenses). All tools act as the owner of the API \
token and only ever see that user's own data. Dates are YYYY-MM-DD, distances are kilometres \
(a motorcycle with odometerUnit \"mi\" has a mile instrument: convert what the user reads off it, \
1 mi = 1.609344 km, and answer in miles), \
fuel is litres. Call list_motorcycles first to learn the motorcycle IDs, and pass an \
idempotency_key when you might retry a write. Motorcycles and their previous owners can be \
created and edited (update_motorcycle, update_previous_owner change only the fields you pass); \
nothing can be deleted. Read-only tokens cannot call the write tools. If firmware tools are \
listed, the user is an administrator who can distribute moto-monitor firmware to all users: \
publish only when they ask for it.";

/// Admin tools, available only to a principal with `firmware_access`.
const FIRMWARE_TOOLS: [&str; 7] = [
    "list_firmware",
    "list_firmware_installations",
    "start_firmware_upload",
    "update_firmware_notes",
    "publish_firmware",
    "withdraw_firmware",
    "delete_firmware_draft",
];

const AUDIT_RETENTION_DAYS: i64 = 90;
const AUDIT_ARGS_MAX_CHARS: usize = 4000;
const DEFAULT_LIST_LIMIT: usize = 50;
const MAX_LIST_LIMIT: usize = 200;
/// How long a client may cache the tool list (5 minutes).
const TOOL_LIST_TTL_MS: u64 = 5 * 60 * 1000;

#[derive(Clone)]
pub struct McpServer {
    pool: SqlitePool,
    config: Config,
    tool_router: ToolRouter<Self>,
}

type ToolResult = Result<CallToolResult, ToolFailure>;

fn json_result(value: Value) -> ToolResult {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
    )]))
}

fn clamp_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIST_LIMIT).clamp(1, MAX_LIST_LIMIT)
}

/// Keep at most `limit` entries of the array under `key` (the handlers
/// return complete lists; MCP responses should stay bounded).
fn truncate_list(mut value: Value, key: &str, limit: usize) -> Value {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        items.truncate(limit);
    }
    value
}

// MARK: - Parameter types
//
// `deny_unknown_fields` turns a hallucinated argument into an error instead of
// silently ignoring it — the model then sees exactly which field was wrong.

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotorcycleIdParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListFirmwareParams {
    /// Only images for this board variant (0 = DK with test board, 1 = Rev A).
    pub hardware: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StartFirmwareUploadParams {
    /// Board variant the image was built for (0 = DK with test board,
    /// 1 = Rev A). Ask the user when it is not certain.
    pub hardware: i64,
    /// What is new, shown to the users in the app, in German (up to 4000
    /// characters). One change per line, each starting with "- "; a line
    /// without the dash is shown as a paragraph. Describe what a rider
    /// notices, not the code.
    pub notes: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FirmwareIdParams {
    /// ID of the firmware image (from list_firmware).
    pub firmware_id: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateFirmwareNotesParams {
    /// ID of the firmware image (from list_firmware).
    pub firmware_id: i64,
    /// The new changelog, in German (up to 4000 characters), one change per
    /// line, each starting with "- "; empty removes it.
    pub notes: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RidingSummaryParams {
    /// Calendar year to summarise, e.g. 2024. Omit for every year on record.
    pub year: Option<i32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMaintenanceParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Optional record types to include, e.g. ["service", "fluid"]. Allowed:
    /// tire, battery, brakepad, brakerotor, chain, fluid, general, repair,
    /// service, inspection, location, fuel.
    pub types: Option<Vec<String>>,
    /// Maximum number of records, newest first (default 50, max 200).
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListIssuesParams {
    /// Restrict to one motorcycle; omit for all motorcycles.
    pub motorcycle_id: Option<i64>,
    /// Include issues with status "done" (default false).
    pub include_done: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPartsParams {
    /// Only parts compatible with this motorcycle's model series.
    pub motorcycle_id: Option<i64>,
    /// Case-insensitive substring match on part number, name or manufacturer.
    pub search: Option<String>,
    /// Only parts with nothing on hand (default false).
    pub out_of_stock_only: Option<bool>,
    /// Maximum number of parts (default 50, max 200).
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogMaintenanceParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Date of the work, YYYY-MM-DD.
    pub date: String,
    /// Odometer reading in kilometres at the time of the work.
    pub odo: i64,
    /// Kind of work: tire, battery, brakepad, brakerotor, chain, fluid,
    /// general, repair, service, inspection. Use log_fuel for fuel stops.
    #[serde(rename = "type")]
    pub record_type: String,
    /// What was done (free text, up to 4000 characters).
    pub description: Option<String>,
    /// Total cost in `currency`.
    pub cost: Option<f64>,
    /// ISO currency code, e.g. CHF or EUR. Required when cost is given.
    pub currency: Option<String>,
    /// Brand of the fitted part/fluid (e.g. Michelin, Castrol).
    pub brand: Option<String>,
    /// Product/model of the fitted part/fluid (e.g. Road 6, Power 1 10W-40).
    pub model: Option<String>,
    /// For type "fluid": engineoil, gearboxoil, finaldriveoil,
    /// finaldrivegearboxoil, forkoil, brakefluid, coolant.
    pub fluid_type: Option<String>,
    /// Oil viscosity, e.g. "10W-40".
    pub viscosity: Option<String>,
    /// synthetic, semi-synthetic or mineral.
    pub oil_type: Option<String>,
    /// For tires and brakes: front, rear or sidecar.
    pub tire_position: Option<String>,
    /// Tire size, e.g. "120/70 ZR17".
    pub tire_size: Option<String>,
    /// Tire DOT date code.
    pub dot_code: Option<String>,
    /// For type "battery": lead-acid, gel, agm, lithium-ion, other.
    pub battery_type: Option<String>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing record instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogFuelParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Date of the fuel stop, YYYY-MM-DD.
    pub date: String,
    /// Odometer reading in kilometres at the fuel stop.
    pub odo: i64,
    /// Litres filled.
    pub liters: f64,
    /// Total amount paid in `currency`.
    pub total_cost: Option<f64>,
    /// Price per litre in `currency` (derived from total_cost when omitted).
    pub price_per_liter: Option<f64>,
    /// ISO currency code, e.g. CHF. Required when a cost is given.
    pub currency: Option<String>,
    /// 95E10 (default), 98E5 or Diesel.
    pub fuel_type: Option<String>,
    /// Deprecated and ignored: the trip distance is always derived from the
    /// odometer gap to the previous fuel record, so it stays consistent when
    /// fills are backfilled, corrected or deleted.
    pub trip_distance_km: Option<f64>,
    /// Free-text note.
    pub description: Option<String>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing record instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateIssueParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Short title (up to 200 characters).
    pub title: String,
    /// Odometer reading in kilometres when the issue was noticed.
    pub odo: i64,
    /// Longer description (up to 4000 characters).
    pub description: Option<String>,
    /// low, medium (default) or high.
    pub priority: Option<String>,
    /// Date noticed, YYYY-MM-DD (default today).
    pub date: Option<String>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing issue instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateIssueStatusParams {
    /// ID of the motorcycle the issue belongs to.
    pub motorcycle_id: i64,
    /// ID of the issue (from list_issues).
    pub issue_id: i64,
    /// new, in_progress or done.
    pub status: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddExpenseParams {
    /// Date of the expense, YYYY-MM-DD.
    pub date: String,
    /// Amount in `currency`.
    pub amount: f64,
    /// ISO currency code, e.g. CHF.
    pub currency: String,
    /// Versicherung, Steuern, Vignette, Parkplatz, Ausrüstung or Sonstiges.
    pub category: String,
    /// Free-text description (up to 200 characters).
    pub description: Option<String>,
    /// For recurring expenses: repeat interval in months (1-120).
    pub interval_months: Option<i64>,
    /// Motorcycles this expense is attributed to (from list_motorcycles).
    pub motorcycle_ids: Option<Vec<i64>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePartParams {
    /// Manufacturer part number.
    pub part_number: String,
    /// Human-readable name.
    pub name: String,
    /// Manufacturer/brand (default "Unbekannt").
    pub manufacturer: Option<String>,
    /// Free-text description (up to 4000 characters).
    pub description: Option<String>,
    /// BMW (OEM) part number this aftermarket part replaces, if any.
    pub oem_part_number: Option<String>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing part instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddPartStockParams {
    /// ID of the part (from list_parts).
    pub part_id: i64,
    /// Number of pieces received (default 1).
    pub quantity: Option<i64>,
    /// Purchase price per piece in `currency`.
    pub price: Option<f64>,
    /// ISO currency code, e.g. CHF. Required when price is given.
    pub currency: Option<String>,
    /// Purchase date, YYYY-MM-DD.
    pub purchase_date: Option<String>,
    /// Free-text note (up to 200 characters).
    pub notes: Option<String>,
    /// Used/salvaged piece rather than new (default false).
    pub is_used: Option<bool>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing stock entry instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConsumePartParams {
    /// ID of the part (from list_parts).
    pub part_id: i64,
    /// Number of pieces taken from stock.
    pub quantity: i64,
    /// Date of use, YYYY-MM-DD (default today).
    pub date: Option<String>,
    /// Maintenance record ID to book the parts against (from
    /// list_maintenance or a log_maintenance result).
    pub maintenance_record_id: Option<i64>,
    /// Free-text note (up to 200 characters).
    pub notes: Option<String>,
    /// Client-chosen key (8-64 chars) that makes a retried call return the
    /// existing consumption instead of creating a second one.
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMotorcycleParams {
    /// Manufacturer, e.g. BMW.
    pub make: String,
    /// Model name, e.g. R 100 GS.
    pub model: String,
    /// Build year as YYYY, or month and year as MM/YYYY.
    pub model_year: Option<String>,
    /// Vehicle identification number (frame number).
    pub vin: Option<String>,
    /// Engine number.
    pub engine_number: Option<String>,
    /// Official vehicle register number (Swiss "Stammnummer").
    pub vehicle_nr: Option<String>,
    /// Licence plate.
    pub number_plate: Option<String>,
    /// Date of first registration, YYYY-MM-DD.
    pub first_registration: Option<String>,
    /// Odometer reading in kilometres when the user took the bike over
    /// (default 0).
    pub initial_odo: Option<i64>,
    /// Date the user bought the bike, YYYY-MM-DD.
    pub purchase_date: Option<String>,
    /// Purchase price in `currency`.
    pub purchase_price: Option<f64>,
    /// ISO currency code of the purchase price, e.g. CHF. Required when
    /// purchase_price is given.
    pub currency: Option<String>,
    /// Fuel tank capacity in litres.
    pub fuel_tank_liters: Option<f64>,
    /// Registered as a veteran/classic vehicle (default false).
    pub is_veteran: Option<bool>,
    /// Has a sidecar (default false).
    pub has_sidecar: Option<bool>,
    /// The ownership history is incomplete: there were further previous
    /// owners nobody could identify (default false).
    pub has_unknown_owners: Option<bool>,
    /// Front brake: disc or drum.
    pub front_brake_type: Option<String>,
    /// Rear brake: disc or drum.
    pub rear_brake_type: Option<String>,
    /// Sidecar brake: disc or drum.
    pub sidecar_brake_type: Option<String>,
    /// Final drive: chain or shaft.
    pub drive_type: Option<String>,
    /// Unit the bike's instrument counts in, for display in the user's apps:
    /// km or mi. Distances passed to and returned by the tools stay in
    /// kilometres; existing readings are not converted.
    pub odometer_unit: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMotorcycleParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Manufacturer, e.g. BMW.
    pub make: Option<String>,
    /// Model name, e.g. R 100 GS.
    pub model: Option<String>,
    /// Build year as YYYY, or month and year as MM/YYYY.
    pub model_year: Option<String>,
    /// Vehicle identification number (frame number).
    pub vin: Option<String>,
    /// Engine number.
    pub engine_number: Option<String>,
    /// Official vehicle register number (Swiss "Stammnummer").
    pub vehicle_nr: Option<String>,
    /// Licence plate.
    pub number_plate: Option<String>,
    /// Date of first registration, YYYY-MM-DD.
    pub first_registration: Option<String>,
    /// Odometer reading in kilometres when the user took the bike over.
    pub initial_odo: Option<i64>,
    /// Current odometer reading in kilometres entered by hand; it counts
    /// when it is higher than the latest logged record.
    pub manual_odo: Option<i64>,
    /// Date the user bought the bike, YYYY-MM-DD.
    pub purchase_date: Option<String>,
    /// Purchase price in `currency`.
    pub purchase_price: Option<f64>,
    /// ISO currency code of the purchase price, e.g. CHF. When omitted the
    /// currency already stored on the motorcycle is used.
    pub currency: Option<String>,
    /// Fuel tank capacity in litres.
    pub fuel_tank_liters: Option<f64>,
    /// Registered as a veteran/classic vehicle.
    pub is_veteran: Option<bool>,
    /// Has a sidecar.
    pub has_sidecar: Option<bool>,
    /// The ownership history is incomplete: there were further previous
    /// owners nobody could identify.
    pub has_unknown_owners: Option<bool>,
    /// Front brake: disc or drum.
    pub front_brake_type: Option<String>,
    /// Rear brake: disc or drum.
    pub rear_brake_type: Option<String>,
    /// Sidecar brake: disc or drum.
    pub sidecar_brake_type: Option<String>,
    /// Final drive: chain or shaft.
    pub drive_type: Option<String>,
    /// Unit the bike's instrument counts in, for display in the user's apps:
    /// km or mi. Distances passed to and returned by the tools stay in
    /// kilometres; existing readings are not converted.
    pub odometer_unit: Option<String>,
    /// Lifecycle status: active or sold. A sold motorcycle keeps its whole
    /// history; set it back to active to undo.
    pub status: Option<String>,
    /// Date the bike was sold, YYYY-MM-DD.
    pub sold_date: Option<String>,
    /// Sale price in `sale_currency`.
    pub sale_price: Option<f64>,
    /// ISO currency code of the sale price. When omitted the sale currency
    /// already stored on the motorcycle is used.
    pub sale_currency: Option<String>,
    /// Name of the buyer.
    pub buyer_name: Option<String>,
    /// Odometer reading in kilometres at the sale.
    pub sale_odo: Option<i64>,
    /// Optional fields to empty, by parameter name. Allowed: model_year,
    /// vin, engine_number, vehicle_nr, number_plate, first_registration,
    /// manual_odo, purchase_date, purchase_price, fuel_tank_liters,
    /// front_brake_type, rear_brake_type, sidecar_brake_type, drive_type,
    /// sold_date, sale_price, buyer_name, sale_odo.
    pub clear: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddPreviousOwnerParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// First name.
    pub name: String,
    /// Family name.
    pub surname: String,
    /// When this owner bought the bike: a year (YYYY) or a date
    /// (YYYY-MM-DD).
    pub purchase_date: Option<String>,
    /// Street and house number.
    pub address: Option<String>,
    /// City.
    pub city: Option<String>,
    /// Postcode.
    pub postcode: Option<String>,
    /// Country.
    pub country: Option<String>,
    /// Phone number.
    pub phone_number: Option<String>,
    /// Email address.
    pub email: Option<String>,
    /// Free-text notes about this owner (up to 4000 characters).
    pub comments: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePreviousOwnerParams {
    /// ID of the motorcycle the owner belongs to.
    pub motorcycle_id: i64,
    /// ID of the previous owner (from list_previous_owners).
    pub owner_id: i64,
    /// First name.
    pub name: Option<String>,
    /// Family name.
    pub surname: Option<String>,
    /// When this owner bought the bike: a year (YYYY) or a date
    /// (YYYY-MM-DD).
    pub purchase_date: Option<String>,
    /// Street and house number.
    pub address: Option<String>,
    /// City.
    pub city: Option<String>,
    /// Postcode.
    pub postcode: Option<String>,
    /// Country.
    pub country: Option<String>,
    /// Phone number.
    pub phone_number: Option<String>,
    /// Email address.
    pub email: Option<String>,
    /// Free-text notes about this owner (up to 4000 characters). Replaces
    /// the existing notes and their formatting.
    pub comments: Option<String>,
    /// Optional fields to empty, by parameter name. Allowed: purchase_date,
    /// address, city, postcode, country, phone_number, email, comments.
    pub clear: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReorderPreviousOwnersParams {
    /// ID of the motorcycle (from list_motorcycles).
    pub motorcycle_id: i64,
    /// Every previous-owner ID of this motorcycle exactly once, in the
    /// order they should be shown.
    pub owner_ids: Vec<i64>,
}

/// The motorcycle attributes `create_motorcycle` and `update_motorcycle`
/// share, so both validate them through one code path.
#[derive(Default)]
struct MotorcycleAttrs {
    make: Option<String>,
    model: Option<String>,
    model_year: Option<String>,
    vin: Option<String>,
    engine_number: Option<String>,
    vehicle_nr: Option<String>,
    number_plate: Option<String>,
    first_registration: Option<String>,
    initial_odo: Option<i64>,
    manual_odo: Option<i64>,
    purchase_date: Option<String>,
    fuel_tank_liters: Option<f64>,
    is_veteran: Option<bool>,
    has_sidecar: Option<bool>,
    has_unknown_owners: Option<bool>,
    front_brake_type: Option<String>,
    rear_brake_type: Option<String>,
    sidecar_brake_type: Option<String>,
    drive_type: Option<String>,
    odometer_unit: Option<String>,
    status: Option<String>,
    sold_date: Option<String>,
    buyer_name: Option<String>,
    sale_odo: Option<i64>,
}

impl MotorcycleAttrs {
    /// Validate every given attribute and render it under the form key the
    /// motorcycle handlers read. Absent attributes produce no entry, which
    /// the handlers treat as "default" (create) or "keep" (update).
    fn into_fields(self) -> v::Validated<FieldMap> {
        let mut fields = FieldMap::new();
        let mut put = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                fields.insert(key.to_string(), value);
            }
        };
        let opt_date = |field: &str, value: Option<String>| match value {
            Some(d) => v::date(field, &d).map(Some),
            None => Ok(None),
        };
        let opt_km = |field: &str, value: Option<i64>| match value {
            Some(km) => v::km(field, km).map(|km| Some(km.to_string())),
            None => Ok(None),
        };
        let flag = |value: Option<bool>| value.map(|b| b.to_string());

        put(
            "make",
            v::text("make", self.make.as_deref(), v::SHORT_TEXT)?,
        );
        put(
            "model",
            v::text("model", self.model.as_deref(), v::SHORT_TEXT)?,
        );
        put(
            "fabricationDate",
            match self.model_year.as_deref() {
                Some(y) => Some(v::model_year("model_year", y)?),
                None => None,
            },
        );
        put("vin", v::text("vin", self.vin.as_deref(), v::SHORT_TEXT)?);
        put(
            "engineNumber",
            v::text(
                "engine_number",
                self.engine_number.as_deref(),
                v::SHORT_TEXT,
            )?,
        );
        put(
            "vehicleNr",
            v::text("vehicle_nr", self.vehicle_nr.as_deref(), v::SHORT_TEXT)?,
        );
        put(
            "numberPlate",
            v::text("number_plate", self.number_plate.as_deref(), v::SHORT_TEXT)?,
        );
        put(
            "firstRegistration",
            opt_date("first_registration", self.first_registration)?,
        );
        put("initialOdo", opt_km("initial_odo", self.initial_odo)?);
        put("manualOdo", opt_km("manual_odo", self.manual_odo)?);
        put(
            "purchaseDate",
            opt_date("purchase_date", self.purchase_date)?,
        );
        put(
            "fuelTankSize",
            match self.fuel_tank_liters {
                Some(l) => Some(v::tank_liters("fuel_tank_liters", l)?.to_string()),
                None => None,
            },
        );
        put("isVeteran", flag(self.is_veteran));
        put("hasSidecar", flag(self.has_sidecar));
        put("hasUnknownOwners", flag(self.has_unknown_owners));
        for (key, field, value) in [
            ("frontBrakeType", "front_brake_type", &self.front_brake_type),
            ("rearBrakeType", "rear_brake_type", &self.rear_brake_type),
            (
                "sidecarBrakeType",
                "sidecar_brake_type",
                &self.sidecar_brake_type,
            ),
        ] {
            put(
                key,
                v::optional_one_of(field, value.as_deref(), v::BRAKE_TYPES)?,
            );
        }
        put(
            "driveType",
            v::optional_one_of("drive_type", self.drive_type.as_deref(), v::DRIVE_TYPES)?,
        );
        put(
            "odometerUnit",
            v::optional_one_of(
                "odometer_unit",
                self.odometer_unit.as_deref(),
                v::ODOMETER_UNITS,
            )?,
        );
        put(
            "status",
            v::optional_one_of("status", self.status.as_deref(), v::MOTORCYCLE_STATUSES)?,
        );
        put("soldDate", opt_date("sold_date", self.sold_date)?);
        put(
            "buyerName",
            v::text("buyer_name", self.buyer_name.as_deref(), v::SHORT_TEXT)?,
        );
        put("saleOdo", opt_km("sale_odo", self.sale_odo)?);
        Ok(fields)
    }
}

/// `clear` names of `update_motorcycle` and the form keys they empty.
const MOTORCYCLE_CLEARABLE: &[(&str, &[&str])] = &[
    ("model_year", &["fabricationDate"]),
    ("vin", &["vin"]),
    ("engine_number", &["engineNumber"]),
    ("vehicle_nr", &["vehicleNr"]),
    ("number_plate", &["numberPlate"]),
    ("first_registration", &["firstRegistration"]),
    ("manual_odo", &["manualOdo"]),
    ("purchase_date", &["purchaseDate"]),
    (
        "purchase_price",
        &["purchasePrice", "normalizedPurchasePrice"],
    ),
    ("fuel_tank_liters", &["fuelTankSize"]),
    ("front_brake_type", &["frontBrakeType"]),
    ("rear_brake_type", &["rearBrakeType"]),
    ("sidecar_brake_type", &["sidecarBrakeType"]),
    ("drive_type", &["driveType"]),
    ("sold_date", &["soldDate"]),
    ("sale_price", &["salePrice", "normalizedSalePrice"]),
    ("buyer_name", &["buyerName"]),
    ("sale_odo", &["saleOdo"]),
];

/// `clear` names of `update_previous_owner` and their request keys.
const OWNER_CLEARABLE: &[(&str, &str)] = &[
    ("purchase_date", "purchaseDate"),
    ("address", "address"),
    ("city", "city"),
    ("postcode", "postcode"),
    ("country", "country"),
    ("phone_number", "phoneNumber"),
    ("email", "email"),
    ("comments", "comments"),
];

/// Validate a `clear` list against the allowed names; duplicates collapse.
fn clear_list(clear: Option<Vec<String>>, allowed: &[&str]) -> v::Validated<Vec<String>> {
    let mut names = Vec::new();
    for name in clear.unwrap_or_default() {
        let name = v::one_of("clear", &name, allowed)?;
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

// MARK: - Tools

#[tool_router]
impl McpServer {
    pub fn new(pool: SqlitePool, config: Config) -> Self {
        Self {
            pool,
            config,
            tool_router: Self::tool_router(),
        }
    }

    fn state(&self) -> State<SqlitePool> {
        State(self.pool.clone())
    }

    // ---- read tools -------------------------------------------------------

    #[tool(
        name = "list_motorcycles",
        description = "List the user's motorcycles with their IDs, status (active/sold), latest odometer reading and open-issue count. Call this first to resolve motorcycle IDs.",
        annotations(title = "List motorcycles", read_only_hint = true)
    )]
    async fn list_motorcycles(&self, Extension(p): Extension<McpPrincipal>) -> ToolResult {
        let Json(value) =
            handlers::motorcycles::list_motorcycles(self.state(), AuthUser(p.user)).await?;
        json_result(value)
    }

    #[tool(
        name = "get_fleet_overview",
        description = "Fleet dashboard: per-motorcycle current odometer, kilometres this year, open issues, next inspection, current location and which service items are overdue, plus yearly totals.",
        annotations(title = "Fleet overview", read_only_hint = true)
    )]
    async fn get_fleet_overview(&self, Extension(p): Extension<McpPrincipal>) -> ToolResult {
        let Json(value) = handlers::home::get_home_data(
            self.state(),
            State(self.config.clone()),
            AuthUser(p.user),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "get_riding_summary",
        description = "Where and how much the user rode: per-year kilometres, litres, fuel cost, riding days, countries visited (with km per country), farthest point from home, season start/end, multi-day tours (dates, km, stops, countries) and the most-visited fuel stations. Pass `year` for one year, omit it for all years. Distances between fuel stops are odometer deltas; a tour is a run of stops more than 80 km from home spanning several days.",
        annotations(title = "Riding summary", read_only_hint = true)
    )]
    async fn get_riding_summary(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<RidingSummaryParams>,
    ) -> ToolResult {
        let payload = handlers::map::compute_map(&self.pool, p.user.id).await?;
        let year = args.year;
        let years: Vec<_> = payload
            .years
            .iter()
            .filter(|y| year.is_none_or(|wanted| y.year == wanted))
            .collect();
        let tours: Vec<_> = payload
            .tours
            .iter()
            .filter(|t| year.is_none_or(|wanted| t.year == wanted))
            .collect();
        let stops_in_scope = |l: &crate::map_analysis::LocationOut| match year {
            Some(wanted) => l
                .years
                .get(&wanted.to_string())
                .map(|y| y.fuel_stops)
                .unwrap_or(0),
            None => l.fuel_stops,
        };
        let mut stations: Vec<_> = payload
            .locations
            .iter()
            .filter(|l| stops_in_scope(l) > 0)
            .collect();
        stations.sort_by(|a, b| {
            stops_in_scope(b)
                .cmp(&stops_in_scope(a))
                .then(a.name.cmp(&b.name))
        });
        let top_locations: Vec<Value> = stations
            .into_iter()
            .take(10)
            .map(|l| {
                json!({
                    "id": l.id,
                    "name": l.name,
                    "type": l.location_type,
                    "countryCode": l.country_code,
                    "fuelStops": stops_in_scope(l),
                    "distanceFromHomeKm": l.distance_from_home_km,
                })
            })
            .collect();
        json_result(json!({
            "year": year,
            "home": payload.home,
            "years": years,
            "tours": tours,
            "topLocations": top_locations,
            "motorcycles": payload.motorcycles,
        }))
    }

    #[tool(
        name = "list_maintenance",
        description = "Maintenance history of one motorcycle, newest first: services, fluid changes, tires, brakes, repairs, inspections and fuel stops with odometer, cost and details. `description` is plain text; `descriptionMarkup` is its formatted twin (**bold**, *italic*, [red]/[yellow]/[blue] tags) when present.",
        annotations(title = "List maintenance records", read_only_hint = true)
    )]
    async fn list_maintenance(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ListMaintenanceParams>,
    ) -> ToolResult {
        let all_types: Vec<&str> = v::MAINTENANCE_TYPES
            .iter()
            .copied()
            .chain(["location", "fuel"])
            .collect();
        let types = match args.types {
            None => None,
            Some(list) => {
                let mut validated = Vec::with_capacity(list.len());
                for t in list {
                    validated.push(v::one_of("types", &t, &all_types)?);
                }
                Some(validated.join(","))
            }
        };
        let Json(value) = handlers::maintenance::list_maintenance(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Query(MaintenanceFilter { types, since: None }),
        )
        .await?;
        json_result(truncate_list(
            value,
            "maintenanceRecords",
            clamp_limit(args.limit),
        ))
    }

    #[tool(
        name = "list_issues",
        description = "Open issues (known defects, to-dos) across all motorcycles or for one motorcycle, with priority, status and the odometer reading when noticed. `description` is plain text; `descriptionMarkup` is its formatted twin when present.",
        annotations(title = "List issues", read_only_hint = true)
    )]
    async fn list_issues(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ListIssuesParams>,
    ) -> ToolResult {
        if let Some(mid) = args.motorcycle_id {
            verify_motorcycle_ownership(&self.pool, mid, p.user.id).await?;
        }
        let include_done = args.include_done.unwrap_or(false);
        // Ownership is enforced by the join on the user's motorcycles.
        let issues = sqlx::query_as::<_, crate::models::Issue>(
            "SELECT i.* FROM issues i \
             JOIN motorcycles m ON m.id = i.motorcycleId \
             WHERE m.userId = ? AND i.deletedAt IS NULL \
               AND (? IS NULL OR i.motorcycleId = ?) \
               AND (? OR i.status != 'done') \
             ORDER BY CASE i.priority WHEN 'high' THEN 0 WHEN 'medium' THEN 1 ELSE 2 END, \
                      i.date DESC, i.id DESC \
             LIMIT ?",
        )
        .bind(p.user.id)
        .bind(args.motorcycle_id)
        .bind(args.motorcycle_id)
        .bind(include_done)
        .bind(MAX_LIST_LIMIT as i64)
        .fetch_all(&self.pool)
        .await?;
        json_result(json!({ "issues": issues }))
    }

    #[tool(
        name = "list_parts",
        description = "Parts inventory: part numbers, names, manufacturers and the quantity on hand (stock minus consumption). Optionally filtered by motorcycle compatibility, a search term, or out-of-stock only. `description` is plain text; `descriptionMarkup` is its formatted twin when present.",
        annotations(title = "List parts", read_only_hint = true)
    )]
    async fn list_parts(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ListPartsParams>,
    ) -> ToolResult {
        let search =
            v::text("search", args.search.as_deref(), v::SHORT_TEXT)?.map(|s| s.to_lowercase());
        let Json(mut value) = handlers::parts::list_parts(
            self.state(),
            AuthUser(p.user),
            Query(PartsFilter {
                since: None,
                motorcycle_id: args.motorcycle_id,
            }),
        )
        .await?;
        if let Some(parts) = value.get_mut("parts").and_then(Value::as_array_mut) {
            let out_of_stock_only = args.out_of_stock_only.unwrap_or(false);
            parts.retain(|part| {
                let matches_search = search.as_deref().is_none_or(|needle| {
                    ["partNumber", "oemPartNumber", "name", "manufacturer"]
                        .iter()
                        .any(|key| {
                            part.get(key)
                                .and_then(Value::as_str)
                                .is_some_and(|s| s.to_lowercase().contains(needle))
                        })
                });
                let on_hand = part.get("onHand").and_then(Value::as_i64).unwrap_or(0);
                matches_search && (!out_of_stock_only || on_hand <= 0)
            });
            parts.truncate(clamp_limit(args.limit));
        }
        json_result(value)
    }

    #[tool(
        name = "list_expenses",
        description = "Recurring and one-off fleet expenses (insurance, tax, vignette, parking, gear) with amount, currency, interval and the motorcycles they are attributed to. `description` is plain text; `descriptionMarkup` is its formatted twin when present.",
        annotations(title = "List expenses", read_only_hint = true)
    )]
    async fn list_expenses(&self, Extension(p): Extension<McpPrincipal>) -> ToolResult {
        let Json(value) = handlers::expenses::list_expenses(self.state(), AuthUser(p.user)).await?;
        json_result(value)
    }

    #[tool(
        name = "list_torque_specs",
        description = "Torque specifications recorded for one motorcycle (component, value in Nm, notes). `description` is plain text; `descriptionMarkup` is its formatted twin (**bold**, *italic*, [red]/[yellow]/[blue] tags) when present.",
        annotations(title = "List torque specs", read_only_hint = true)
    )]
    async fn list_torque_specs(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<MotorcycleIdParams>,
    ) -> ToolResult {
        let Json(value) = handlers::torque_specs::list_torque_specs(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Query(TorqueFilter { since: None }),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "list_previous_owners",
        description = "Previous owners of one motorcycle in display order: name, when they bought the bike, contact details and notes. `comments` is plain text; `commentsMarkup` is its formatted twin when present. Whether further, unidentified owners exist is the motorcycle's `hasUnknownOwners` flag (list_motorcycles).",
        annotations(title = "List previous owners", read_only_hint = true)
    )]
    async fn list_previous_owners(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<MotorcycleIdParams>,
    ) -> ToolResult {
        let Json(value) = handlers::previous_owners::list_previous_owners(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
        )
        .await?;
        json_result(value)
    }

    // ---- write tools (additive only) -------------------------------------

    #[tool(
        name = "log_maintenance",
        description = "Record completed maintenance work on a motorcycle (service, fluid change, tires, brakes, chain, battery, repair, inspection). Additive: creates one record and never edits or deletes existing ones. Use log_fuel for fuel stops.",
        annotations(
            title = "Log maintenance",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn log_maintenance(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<LogMaintenanceParams>,
    ) -> ToolResult {
        let record_type = v::one_of("type", &args.record_type, v::MAINTENANCE_TYPES)?;
        let fluid_type =
            v::optional_one_of("fluid_type", args.fluid_type.as_deref(), v::FLUID_TYPES)?;
        if record_type == "fluid" && fluid_type.is_none() {
            return Err(v::Invalid("fluid_type is required for type \"fluid\"".to_string()).into());
        }
        let (cost, normalized_cost, currency) = self
            .priced("cost", args.cost, args.currency.as_deref())
            .await?;

        let body = MaintenanceRequest {
            date: Some(v::date("date", &args.date)?),
            odo: Some(v::odo(args.odo)?),
            odo_offset: None,
            record_type: Some(record_type),
            cost,
            normalized_cost,
            currency,
            description: v::text("description", args.description.as_deref(), v::LONG_TEXT)?,
            description_markup: None,
            brand: v::text("brand", args.brand.as_deref(), v::SHORT_TEXT)?,
            model: v::text("model", args.model.as_deref(), v::SHORT_TEXT)?,
            tire_position: v::optional_one_of(
                "tire_position",
                args.tire_position.as_deref(),
                v::TIRE_POSITIONS,
            )?,
            tire_size: v::text("tire_size", args.tire_size.as_deref(), v::SHORT_TEXT)?,
            dot_code: v::text("dot_code", args.dot_code.as_deref(), v::SHORT_TEXT)?,
            battery_type: v::optional_one_of(
                "battery_type",
                args.battery_type.as_deref(),
                v::BATTERY_TYPES,
            )?,
            fluid_type,
            viscosity: v::text("viscosity", args.viscosity.as_deref(), v::SHORT_TEXT)?,
            oil_type: v::optional_one_of("oil_type", args.oil_type.as_deref(), v::OIL_TYPES)?,
            location_id: None,
            fuel_type: None,
            fuel_amount: None,
            price_per_unit: None,
            fuel_consumption: None,
            trip_distance: None,
            fuel_additive_added: None,
            lead_substitute_added: None,
            full_tank: None,
            parent_id: None,
            bundled_items: None,
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) = handlers::maintenance::create_maintenance(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "log_fuel",
        description = "Record a fuel stop (litres, cost, odometer). Consumption per 100 km is derived from the previous fuel stop automatically. Additive: never edits or deletes.",
        annotations(
            title = "Log fuel stop",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn log_fuel(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<LogFuelParams>,
    ) -> ToolResult {
        let liters = v::liters(args.liters)?;
        let total = match args.total_cost {
            Some(c) => Some(v::amount("total_cost", c)?),
            None => None,
        };
        let per_liter = match args.price_per_liter {
            Some(ppl) => Some(v::amount("price_per_liter", ppl)?),
            None => total.map(|t| ((t / liters) * 1000.0).round() / 1000.0),
        };
        let total = total.or(per_liter.map(|ppl| ((ppl * liters) * 100.0).round() / 100.0));
        let (cost, normalized_cost, currency) = self
            .priced("total_cost", total, args.currency.as_deref())
            .await?;
        let trip_distance = match args.trip_distance_km {
            Some(d) if d.is_finite() && d > 0.0 && d <= 5_000.0 => Some(d),
            Some(_) => {
                return Err(
                    v::Invalid("trip_distance_km must be between 0 and 5000".to_string()).into(),
                )
            }
            None => None,
        };

        let body = MaintenanceRequest {
            date: Some(v::date("date", &args.date)?),
            odo: Some(v::odo(args.odo)?),
            odo_offset: None,
            record_type: Some("fuel".to_string()),
            cost,
            normalized_cost,
            currency,
            description: v::text("description", args.description.as_deref(), v::LONG_TEXT)?,
            description_markup: None,
            brand: None,
            model: None,
            tire_position: None,
            tire_size: None,
            dot_code: None,
            battery_type: None,
            fluid_type: None,
            viscosity: None,
            oil_type: None,
            location_id: None,
            fuel_type: Some(
                v::optional_one_of("fuel_type", args.fuel_type.as_deref(), v::FUEL_TYPES)?
                    .unwrap_or_else(|| v::FUEL_TYPES[0].to_string()),
            ),
            fuel_amount: Some(liters),
            price_per_unit: per_liter,
            fuel_consumption: None,
            trip_distance,
            fuel_additive_added: None,
            lead_substitute_added: None,
            full_tank: None,
            parent_id: None,
            bundled_items: None,
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) = handlers::maintenance::create_maintenance(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "create_issue",
        description = "Open a new issue (defect, to-do) on a motorcycle. Additive: never edits or deletes.",
        annotations(
            title = "Create issue",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_issue(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<CreateIssueParams>,
    ) -> ToolResult {
        let body = CreateIssueRequest {
            odo: v::odo(args.odo)?,
            odo_offset: None,
            title: v::required_text("title", &args.title, v::SHORT_TEXT)?,
            description: v::text("description", args.description.as_deref(), v::LONG_TEXT)?,
            description_markup: None,
            priority: v::optional_one_of(
                "priority",
                args.priority.as_deref(),
                v::ISSUE_PRIORITIES,
            )?,
            status: None,
            date: match args.date.as_deref() {
                Some(d) => Some(v::date("date", d)?),
                None => None,
            },
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) = handlers::issues::create_issue(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "update_issue_status",
        description = "Move an issue to new, in_progress or done. This is the only field an MCP client can change on an issue.",
        annotations(
            title = "Update issue status",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_issue_status(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<UpdateIssueStatusParams>,
    ) -> ToolResult {
        let body = UpdateIssueRequest {
            odo: None,
            odo_offset: None,
            title: None,
            description: None,
            description_markup: None,
            priority: None,
            status: Some(v::one_of("status", &args.status, v::ISSUE_STATUSES)?),
            date: None,
        };
        let Json(value) = handlers::issues::update_issue(
            self.state(),
            AuthUser(p.user),
            Path((args.motorcycle_id, args.issue_id)),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "add_expense",
        description = "Record a fleet expense such as insurance, tax, vignette, parking or gear, optionally recurring and attributed to specific motorcycles. Additive: never edits or deletes.",
        annotations(
            title = "Add expense",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn add_expense(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<AddExpenseParams>,
    ) -> ToolResult {
        let currency = v::currency(&self.pool, &args.currency).await?;
        let interval_months = match args.interval_months {
            None => None,
            Some(m) if (1..=120).contains(&m) => Some(m),
            Some(_) => {
                return Err(
                    v::Invalid("interval_months must be between 1 and 120".to_string()).into(),
                )
            }
        };
        let motorcycle_ids = args.motorcycle_ids.unwrap_or_default();
        if motorcycle_ids.len() > 50 {
            return Err(v::Invalid("motorcycle_ids: too many entries".to_string()).into());
        }
        for mid in &motorcycle_ids {
            verify_motorcycle_ownership(&self.pool, *mid, p.user.id).await?;
        }
        let body = ExpenseRequest {
            date: Some(v::date("date", &args.date)?),
            amount: Some(v::amount("amount", args.amount)?),
            currency: Some(currency.code),
            category: Some(v::one_of(
                "category",
                &args.category,
                v::EXPENSE_CATEGORIES,
            )?),
            description: v::text("description", args.description.as_deref(), v::SHORT_TEXT)?,
            description_markup: None,
            interval_months,
            motorcycle_ids,
        };
        let (_, Json(value)) =
            handlers::expenses::create_expense(self.state(), AuthUser(p.user), Json(body)).await?;
        json_result(value)
    }

    #[tool(
        name = "create_part",
        description = "Add a part to the user's private parts catalogue (no stock yet — use add_part_stock afterwards). Additive: never edits or deletes.",
        annotations(
            title = "Create part",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_part(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<CreatePartParams>,
    ) -> ToolResult {
        let body = CreatePartRequest {
            part_number: v::required_text("part_number", &args.part_number, v::SHORT_TEXT)?,
            name: v::required_text("name", &args.name, v::SHORT_TEXT)?,
            manufacturer: v::text("manufacturer", args.manufacturer.as_deref(), v::SHORT_TEXT)?,
            description: v::text("description", args.description.as_deref(), v::LONG_TEXT)?,
            description_markup: None,
            // Never publish to the shared catalogue from an AI client.
            is_public: Some(false),
            series_ids: None,
            oem_part_number: v::text(
                "oem_part_number",
                args.oem_part_number.as_deref(),
                v::SHORT_TEXT,
            )?,
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) =
            handlers::parts::create_part(self.state(), AuthUser(p.user), Json(body)).await?;
        json_result(value)
    }

    #[tool(
        name = "add_part_stock",
        description = "Book received pieces of a part into stock (purchase). Additive: never edits or deletes.",
        annotations(
            title = "Add part stock",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn add_part_stock(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<AddPartStockParams>,
    ) -> ToolResult {
        let (price, normalized_price, currency) = self
            .priced("price", args.price, args.currency.as_deref())
            .await?;
        let body = CreatePartStockRequest {
            part_id: args.part_id,
            quantity: Some(v::quantity("quantity", args.quantity.unwrap_or(1))?),
            price,
            currency,
            normalized_price,
            purchase_date: match args.purchase_date.as_deref() {
                Some(d) => Some(v::date("purchase_date", d)?),
                None => None,
            },
            storage_location_id: None,
            notes: v::text("notes", args.notes.as_deref(), v::SHORT_TEXT)?,
            notes_markup: None,
            is_used: args.is_used,
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) =
            handlers::parts::create_part_stock(self.state(), AuthUser(p.user), Json(body)).await?;
        json_result(value)
    }

    #[tool(
        name = "consume_part",
        description = "Take pieces of a part out of stock, optionally booking them against a maintenance record so the record's parts cost is updated. Additive: never edits or deletes.",
        annotations(
            title = "Consume part",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn consume_part(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ConsumePartParams>,
    ) -> ToolResult {
        let body = CreatePartConsumptionRequest {
            part_id: args.part_id,
            quantity: v::quantity("quantity", args.quantity)?,
            maintenance_record_id: args.maintenance_record_id,
            date: match args.date.as_deref() {
                Some(d) => Some(v::date("date", d)?),
                None => None,
            },
            notes: v::text("notes", args.notes.as_deref(), v::SHORT_TEXT)?,
            client_id: v::idempotency_key(args.idempotency_key.as_deref())?,
        };
        let (_, Json(value)) =
            handlers::parts::create_part_consumption(self.state(), AuthUser(p.user), Json(body))
                .await?;
        json_result(value)
    }

    // ---- motorcycles and previous owners (create and edit, no delete) ----

    #[tool(
        name = "create_motorcycle",
        description = "Add a motorcycle to the user's garage. Only make and model are required. There is no idempotency key: check list_motorcycles before retrying so the bike is not added twice. Photos, the model series and odometer replacements are managed in the app.",
        annotations(
            title = "Create motorcycle",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn create_motorcycle(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<CreateMotorcycleParams>,
    ) -> ToolResult {
        // Required on create; `into_fields` would silently skip a blank.
        v::required_text("make", &args.make, v::SHORT_TEXT)?;
        v::required_text("model", &args.model, v::SHORT_TEXT)?;
        let mut fields = MotorcycleAttrs {
            make: Some(args.make),
            model: Some(args.model),
            model_year: args.model_year,
            vin: args.vin,
            engine_number: args.engine_number,
            vehicle_nr: args.vehicle_nr,
            number_plate: args.number_plate,
            first_registration: args.first_registration,
            initial_odo: args.initial_odo,
            purchase_date: args.purchase_date,
            fuel_tank_liters: args.fuel_tank_liters,
            is_veteran: args.is_veteran,
            has_sidecar: args.has_sidecar,
            has_unknown_owners: args.has_unknown_owners,
            front_brake_type: args.front_brake_type,
            rear_brake_type: args.rear_brake_type,
            sidecar_brake_type: args.sidecar_brake_type,
            drive_type: args.drive_type,
            odometer_unit: args.odometer_unit,
            ..Default::default()
        }
        .into_fields()?;
        self.price_fields(
            &mut fields,
            ("purchase_price", "currency"),
            ("purchasePrice", "normalizedPurchasePrice", "currencyCode"),
            (args.purchase_price, args.currency.as_deref()),
            (None, None),
        )
        .await?;

        let (_, Json(value)) =
            handlers::motorcycles::create_motorcycle_from_fields(&self.pool, &p.user, fields, None)
                .await?;
        json_result(value)
    }

    #[tool(
        name = "update_motorcycle",
        description = "Edit a motorcycle's master data, or mark it as sold (status \"sold\" with sold_date, sale_price, buyer_name, sale_odo). Only the fields you pass change; list an optional field under `clear` to empty it. Cannot delete a motorcycle or touch its maintenance history.",
        annotations(
            title = "Update motorcycle",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_motorcycle(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<UpdateMotorcycleParams>,
    ) -> ToolResult {
        let existing: Motorcycle =
            handlers::motorcycles::load_owned_motorcycle(&self.pool, args.motorcycle_id, p.user.id)
                .await?;
        for (field, value) in [("make", &args.make), ("model", &args.model)] {
            if let Some(value) = value {
                v::required_text(field, value, v::SHORT_TEXT)?;
            }
        }
        let allowed: Vec<&str> = MOTORCYCLE_CLEARABLE.iter().map(|(name, _)| *name).collect();
        let clear = clear_list(args.clear, &allowed)?;

        let mut fields = MotorcycleAttrs {
            make: args.make,
            model: args.model,
            model_year: args.model_year,
            vin: args.vin,
            engine_number: args.engine_number,
            vehicle_nr: args.vehicle_nr,
            number_plate: args.number_plate,
            first_registration: args.first_registration,
            initial_odo: args.initial_odo,
            manual_odo: args.manual_odo,
            purchase_date: args.purchase_date,
            fuel_tank_liters: args.fuel_tank_liters,
            is_veteran: args.is_veteran,
            has_sidecar: args.has_sidecar,
            has_unknown_owners: args.has_unknown_owners,
            front_brake_type: args.front_brake_type,
            rear_brake_type: args.rear_brake_type,
            sidecar_brake_type: args.sidecar_brake_type,
            drive_type: args.drive_type,
            odometer_unit: args.odometer_unit,
            status: args.status,
            sold_date: args.sold_date,
            buyer_name: args.buyer_name,
            sale_odo: args.sale_odo,
        }
        .into_fields()?;
        self.price_fields(
            &mut fields,
            ("purchase_price", "currency"),
            ("purchasePrice", "normalizedPurchasePrice", "currencyCode"),
            (args.purchase_price, args.currency.as_deref()),
            (existing.purchase_price, existing.currency_code.as_deref()),
        )
        .await?;
        self.price_fields(
            &mut fields,
            ("sale_price", "sale_currency"),
            ("salePrice", "normalizedSalePrice", "saleCurrencyCode"),
            (args.sale_price, args.sale_currency.as_deref()),
            (existing.sale_price, existing.sale_currency_code.as_deref()),
        )
        .await?;

        // The handlers read an empty form value as "clear this column".
        for name in &clear {
            let keys = MOTORCYCLE_CLEARABLE
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, keys)| *keys)
                .unwrap_or_default();
            if fields.contains_key(keys[0]) {
                return Err(v::Invalid(format!(
                    "{name} is both set and listed under clear; pick one"
                ))
                .into());
            }
            for key in keys {
                fields.insert((*key).to_string(), String::new());
            }
        }

        let image = existing.image.clone();
        let Json(value) = handlers::motorcycles::apply_motorcycle_update(
            &self.pool, p.user.id, existing, fields, image,
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "add_previous_owner",
        description = "Record a previous owner of a motorcycle; the new entry goes to the end of the list (reorder_previous_owners changes the order). Additive: never edits or deletes. There is no idempotency key: check list_previous_owners before retrying.",
        annotations(
            title = "Add previous owner",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn add_previous_owner(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<AddPreviousOwnerParams>,
    ) -> ToolResult {
        let body = CreatePreviousOwnerRequest {
            name: v::required_text("name", &args.name, v::SHORT_TEXT)?,
            surname: v::required_text("surname", &args.surname, v::SHORT_TEXT)?,
            purchase_date: match args.purchase_date.as_deref().map(str::trim) {
                Some(d) if !d.is_empty() => Some(v::year_or_date("purchase_date", d)?),
                _ => None,
            },
            address: v::text("address", args.address.as_deref(), v::SHORT_TEXT)?,
            city: v::text("city", args.city.as_deref(), v::SHORT_TEXT)?,
            postcode: v::text("postcode", args.postcode.as_deref(), v::SHORT_TEXT)?,
            country: v::text("country", args.country.as_deref(), v::SHORT_TEXT)?,
            phone_number: v::text("phone_number", args.phone_number.as_deref(), v::SHORT_TEXT)?,
            email: v::email("email", args.email.as_deref())?,
            comments: v::text("comments", args.comments.as_deref(), v::LONG_TEXT)?,
            comments_markup: None,
        };
        let (_, Json(value)) = handlers::previous_owners::create_previous_owner(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "update_previous_owner",
        description = "Edit one previous owner of a motorcycle. Only the fields you pass change; list an optional field under `clear` to empty it. Cannot delete an owner.",
        annotations(
            title = "Update previous owner",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_previous_owner(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<UpdatePreviousOwnerParams>,
    ) -> ToolResult {
        let allowed: Vec<&str> = OWNER_CLEARABLE.iter().map(|(name, _)| *name).collect();
        let clear = clear_list(args.clear, &allowed)?;

        // Built as JSON because the request type tells "absent" (keep) from
        // null (clear) for the purchase date.
        let mut body = serde_json::Map::new();
        let mut put = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                body.insert(key.to_string(), Value::String(value));
            }
        };
        for (key, field, value) in [
            ("name", "name", &args.name),
            ("surname", "surname", &args.surname),
        ] {
            if let Some(value) = value {
                put(key, Some(v::required_text(field, value, v::SHORT_TEXT)?));
            }
        }
        put(
            "purchaseDate",
            match args.purchase_date.as_deref().map(str::trim) {
                Some(d) if !d.is_empty() => Some(v::year_or_date("purchase_date", d)?),
                _ => None,
            },
        );
        for (key, field, value) in [
            ("address", "address", &args.address),
            ("city", "city", &args.city),
            ("postcode", "postcode", &args.postcode),
            ("country", "country", &args.country),
            ("phoneNumber", "phone_number", &args.phone_number),
        ] {
            put(key, v::text(field, value.as_deref(), v::SHORT_TEXT)?);
        }
        put("email", v::email("email", args.email.as_deref())?);
        put(
            "comments",
            v::text("comments", args.comments.as_deref(), v::LONG_TEXT)?,
        );
        for name in &clear {
            let key = OWNER_CLEARABLE
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, key)| *key)
                .unwrap_or_default();
            if body.contains_key(key) {
                return Err(v::Invalid(format!(
                    "{name} is both set and listed under clear; pick one"
                ))
                .into());
            }
            // The purchase date clears with null; the other columns only
            // accept a replacement, so they are emptied with "".
            let empty = if key == "purchaseDate" {
                Value::Null
            } else {
                Value::String(String::new())
            };
            body.insert(key.to_string(), empty);
        }
        let body: UpdatePreviousOwnerRequest = serde_json::from_value(Value::Object(body))
            .map_err(|e| AppError::BadRequest(e.to_string()))?;

        let Json(value) = handlers::previous_owners::update_previous_owner(
            self.state(),
            AuthUser(p.user),
            Path((args.motorcycle_id, args.owner_id)),
            Json(body),
        )
        .await?;
        json_result(value)
    }

    #[tool(
        name = "reorder_previous_owners",
        description = "Set the display order of a motorcycle's previous owners. `owner_ids` must contain every owner of the motorcycle exactly once (from list_previous_owners).",
        annotations(
            title = "Reorder previous owners",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn reorder_previous_owners(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ReorderPreviousOwnersParams>,
    ) -> ToolResult {
        if args.owner_ids.len() > MAX_LIST_LIMIT {
            return Err(v::Invalid("owner_ids: too many entries".to_string()).into());
        }
        let Json(value) = handlers::previous_owners::reorder_previous_owners(
            self.state(),
            AuthUser(p.user),
            Path(args.motorcycle_id),
            Json(ReorderPreviousOwnersRequest {
                owner_ids: args.owner_ids,
            }),
        )
        .await?;
        json_result(value)
    }

    // ---- firmware tools (admins, see FIRMWARE_TOOLS) ------------------------

    #[tool(
        name = "list_firmware",
        description = "Firmware images for moto-monitor boards, newest version first, drafts included. `publishedAt` null = draft, which no user sees. The app offers each board the newest published version for its hardware. `signatureVerified` false = the server had no key to check the signature against.",
        annotations(title = "List firmware", read_only_hint = true)
    )]
    async fn list_firmware(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<ListFirmwareParams>,
    ) -> ToolResult {
        let AdminUser(admin) = firmware_admin(p)?;
        let Json(firmware) = handlers::battery_firmware::list_battery_firmware(
            self.state(),
            AuthUser(admin),
            Query(ListQuery {
                hardware: args.hardware,
                include_drafts: true,
            }),
        )
        .await?;
        json_result(json!({ "firmware": firmware }))
    }

    #[tool(
        name = "list_firmware_installations",
        description = "Which firmware the moto-monitor boards of all users run: one entry per board with its user, motorcycle, `firmwareVersion`, `hardware`, when it was reported, and whether a newer published version exists. Null = not reported yet; `updateAvailable` null = cannot be told.",
        annotations(title = "List firmware installations", read_only_hint = true)
    )]
    async fn list_firmware_installations(
        &self,
        Extension(p): Extension<McpPrincipal>,
    ) -> ToolResult {
        let admin = firmware_admin(p)?;
        let Json(installations) =
            handlers::battery_firmware::list_firmware_installations(self.state(), admin).await?;
        json_result(installations)
    }

    #[tool(
        name = "start_firmware_upload",
        description = "Begin uploading a signed firmware image (zephyr.signed.bin). Returns a curl command with a single-use permit; run it where the file is. The image is stored as a draft and its version is read from the file. Users get it only after publish_firmware.",
        annotations(
            title = "Start firmware upload",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn start_firmware_upload(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<StartFirmwareUploadParams>,
    ) -> ToolResult {
        let token_id = p.token_id;
        let AdminUser(admin) = firmware_admin(p)?;
        let notes = v::text("notes", args.notes.as_deref(), FIRMWARE_NOTES)?;
        let permit = handlers::battery_firmware::create_upload_permit(
            &self.pool,
            admin.id,
            token_id,
            args.hardware,
            notes,
        )
        .await?;
        let url = format!("{}/api/battery-firmware/uploads", self.config.public_url);
        json_result(json!({
            "command": format!(
                "curl -sS -X POST '{url}' -H 'Authorization: Bearer {permit}' \
                 -H 'Content-Type: application/octet-stream' --data-binary @zephyr.signed.bin"
            ),
            "expiresInMinutes": PERMIT_TTL_MINUTES,
            "next": "Replace zephyr.signed.bin with the path of the file and run the command. \
                     It answers with the stored draft, including its id and version.",
        }))
    }

    #[tool(
        name = "update_firmware_notes",
        description = "Change the changelog (what is new) of a firmware image. The app shows it before an update, together with those of the versions in between. On a published image the users see the new text at once.",
        annotations(
            title = "Update firmware notes",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_firmware_notes(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<UpdateFirmwareNotesParams>,
    ) -> ToolResult {
        let notes = v::text("notes", Some(&args.notes), FIRMWARE_NOTES)?.unwrap_or_default();
        self.change_firmware(
            p,
            args.firmware_id,
            UpdateFirmwareRequest {
                notes: Some(notes),
                ..Default::default()
            },
        )
        .await
    }

    #[tool(
        name = "publish_firmware",
        description = "Release a firmware image to ALL users with its changelog (`notes`; write one first with update_firmware_notes if it is null): the app offers it to every board of that hardware running an older version. Boards that install it cannot be rolled back from here. Only call this when the user asked to publish this version.",
        annotations(
            title = "Publish firmware",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        )
    )]
    async fn publish_firmware(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<FirmwareIdParams>,
    ) -> ToolResult {
        self.change_firmware(
            p,
            args.firmware_id,
            UpdateFirmwareRequest {
                is_published: Some(true),
                ..Default::default()
            },
        )
        .await
    }

    #[tool(
        name = "withdraw_firmware",
        description = "Stop offering a published firmware image; it becomes a draft again. Boards that already installed it keep running it.",
        annotations(
            title = "Withdraw firmware",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        )
    )]
    async fn withdraw_firmware(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<FirmwareIdParams>,
    ) -> ToolResult {
        self.change_firmware(
            p,
            args.firmware_id,
            UpdateFirmwareRequest {
                is_published: Some(false),
                ..Default::default()
            },
        )
        .await
    }

    #[tool(
        name = "delete_firmware_draft",
        description = "Permanently delete a firmware draft, e.g. to upload the same version again. A published image must be withdrawn first.",
        annotations(
            title = "Delete firmware draft",
            read_only_hint = false,
            destructive_hint = true
        )
    )]
    async fn delete_firmware_draft(
        &self,
        Extension(p): Extension<McpPrincipal>,
        Parameters(args): Parameters<FirmwareIdParams>,
    ) -> ToolResult {
        firmware_admin(p)?;
        // One statement, so an image published a moment ago is not deleted.
        let deleted =
            sqlx::query("DELETE FROM batteryFirmware WHERE id = ? AND publishedAt IS NULL")
                .bind(args.firmware_id)
                .execute(&self.pool)
                .await
                .map_err(AppError::from)?
                .rows_affected();
        if deleted == 0 {
            return Err(AppError::NotFound(
                "no firmware draft with this ID; a published image must be withdrawn first"
                    .to_string(),
            )
            .into());
        }
        json_result(json!({ "deleted": args.firmware_id }))
    }
}

const FIRMWARE_NOTES: usize = handlers::battery_firmware::MAX_NOTES_LEN;

/// `call_tool` already refuses the firmware tools without this right; the
/// tools ask again so none of them depends on its entry in `FIRMWARE_TOOLS`.
fn firmware_admin(p: McpPrincipal) -> Result<AdminUser, ToolFailure> {
    if !p.firmware_access {
        return Err(AppError::Forbidden.into());
    }
    Ok(AdminUser(p.user))
}

impl McpServer {
    async fn change_firmware(
        &self,
        p: McpPrincipal,
        id: i64,
        change: UpdateFirmwareRequest,
    ) -> ToolResult {
        let admin = firmware_admin(p)?;
        let Json(firmware) = handlers::battery_firmware::update_battery_firmware(
            self.state(),
            State(self.config.clone()),
            admin,
            Path(id),
            Json(change),
        )
        .await?;
        json_result(json!({ "firmware": firmware }))
    }

    /// Fill the price / normalized price / currency form keys for a
    /// motorcycle. A new amount or currency falls back to the stored
    /// counterpart, so changing one re-derives the normalized (CHF) value;
    /// an amount with no currency at all is rejected rather than guessed.
    async fn price_fields(
        &self,
        fields: &mut FieldMap,
        (amount_field, currency_field): (&str, &str),
        (amount_key, normalized_key, currency_key): (&str, &str, &str),
        (amount, currency): (Option<f64>, Option<&str>),
        (stored_amount, stored_currency): (Option<f64>, Option<&str>),
    ) -> Result<(), ToolFailure> {
        if amount.is_none() && currency.is_none() {
            return Ok(());
        }
        let Some(amount) = amount.or(stored_amount) else {
            // Currency only, nothing to price yet.
            let cur = v::currency(&self.pool, currency.unwrap_or_default()).await?;
            fields.insert(currency_key.to_string(), cur.code);
            return Ok(());
        };
        let Some(currency) = currency.or(stored_currency) else {
            return Err(v::Invalid(format!(
                "{currency_field} is required when {amount_field} is given"
            ))
            .into());
        };
        let amount = v::amount(amount_field, amount)?;
        let cur = v::currency(&self.pool, currency).await?;
        let normalized = ((amount * cur.conversion_factor) * 100.0).round() / 100.0;
        fields.insert(amount_key.to_string(), amount.to_string());
        fields.insert(normalized_key.to_string(), normalized.to_string());
        fields.insert(currency_key.to_string(), cur.code);
        Ok(())
    }

    /// Validates an optional amount + currency pair and derives the
    /// normalized (CHF) value the way the webapp does. A cost without a
    /// currency is rejected rather than guessed.
    async fn priced(
        &self,
        field: &str,
        amount: Option<f64>,
        currency: Option<&str>,
    ) -> Result<(Option<f64>, Option<f64>, Option<String>), ToolFailure> {
        match (amount, currency) {
            (None, _) => Ok((None, None, None)),
            (Some(_), None) => {
                Err(v::Invalid(format!("currency is required when {field} is given")).into())
            }
            (Some(a), Some(c)) => {
                let a = v::amount(field, a)?;
                let cur = v::currency(&self.pool, c).await?;
                let normalized = ((a * cur.conversion_factor) * 100.0).round() / 100.0;
                Ok((Some(a), Some(normalized), Some(cur.code)))
            }
        }
    }

    fn is_read_only(&self, name: &str) -> bool {
        self.tool_router
            .get(name)
            .and_then(|t| t.annotations.as_ref())
            .and_then(|a| a.read_only_hint)
            .unwrap_or(false)
    }

    async fn audit(
        &self,
        p: &McpPrincipal,
        tool: &str,
        args: &Option<rmcp::model::JsonObject>,
        outcome: &str,
        detail: Option<&str>,
    ) {
        let arguments = args.as_ref().map(|a| {
            let s = Value::Object(a.clone()).to_string();
            if s.chars().count() > AUDIT_ARGS_MAX_CHARS {
                let truncated: String = s.chars().take(AUDIT_ARGS_MAX_CHARS).collect();
                format!("{truncated}…")
            } else {
                s
            }
        });
        let now = Utc::now().to_rfc3339();
        let result = sqlx::query(
            "INSERT INTO mcpAuditLog (tokenId, userId, tool, arguments, outcome, detail, createdAt) \
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(p.token_id)
        .bind(p.user.id)
        .bind(tool)
        .bind(&arguments)
        .bind(outcome)
        .bind(detail)
        .bind(&now)
        .execute(&self.pool)
        .await;
        if let Err(e) = result {
            tracing::error!(
                "Failed to write MCP audit entry for user {}: {}",
                p.user.id,
                e
            );
            return;
        }
        let cutoff = (Utc::now() - chrono::Duration::days(AUDIT_RETENTION_DAYS)).to_rfc3339();
        let _ = sqlx::query("DELETE FROM mcpAuditLog WHERE userId = ? AND createdAt < ?")
            .bind(p.user.id)
            .bind(&cutoff)
            .execute(&self.pool)
            .await;
    }
}

/// Tool-level failure the model can read and act on. Application errors that
/// are the user's concern (not found, bad request, conflict) pass through;
/// everything else is logged and reported generically.
fn failure_to_result(failure: ToolFailure) -> (CallToolResult, String) {
    let message = match failure {
        ToolFailure::Invalid(msg) => format!("Invalid input: {msg}"),
        ToolFailure::App(AppError::NotFound(msg)) => format!("Not found: {msg}"),
        ToolFailure::App(AppError::BadRequest(msg)) => format!("Invalid input: {msg}"),
        ToolFailure::App(AppError::Conflict(msg)) => format!("Conflict: {msg}"),
        ToolFailure::App(AppError::Forbidden) => "Forbidden".to_string(),
        ToolFailure::App(AppError::Unauthorized) => "Unauthorized".to_string(),
        ToolFailure::App(other) => {
            tracing::error!("MCP tool failed: {}", other);
            "Internal error while executing the tool".to_string()
        }
    };
    (
        CallToolResult::error(vec![ContentBlock::text(message.clone())]),
        message,
    )
}

impl rmcp::handler::server::tool::IntoCallToolResult for ToolFailure {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        Ok(failure_to_result(self).0.into())
    }
}

/// Who is calling, as the token middleware established it.
fn principal(context: &RequestContext<RoleServer>) -> Option<&McpPrincipal> {
    context
        .extensions
        .get::<Parts>()?
        .extensions
        .get::<McpPrincipal>()
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        let mut implementation = Implementation::from_build_env();
        implementation.name = "motomanager".to_string();
        implementation.title = Some("MotoManager".to_string());
        implementation.version = env!("CARGO_PKG_VERSION").to_string();
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::default())
            .with_server_info(implementation)
            .with_instructions(SERVER_INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // MCP 2026-07-28 (SEP-2549) makes `ttlMs`/`cacheScope` mandatory on
        // list results; rmcp advertises that revision via `server/discover`
        // and Claude Code rejects a tools/list reply without them. Older
        // peers ignore the extra fields. The tool set is fixed per build
        // and token, so a private, short-lived cache entry is safe.
        let firmware_access = principal(&context).is_some_and(|p| p.firmware_access);
        let mut tools = self.tool_router.list_all();
        tools.retain(|t| firmware_access || !FIRMWARE_TOOLS.contains(&t.name.as_ref()));
        Ok(ListToolsResult {
            result_type: Some(ResultType::COMPLETE),
            tools,
            ttl_ms: Some(TOOL_LIST_TTL_MS),
            cache_scope: Some(CacheScope::Private),
            ..Default::default()
        })
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.tool_router.get(name).cloned()
    }

    /// Central gate for every tool call: resolve the principal the middleware
    /// attached, enforce the token scope, dispatch, and audit the outcome.
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let principal = principal(&context)
            .cloned()
            .ok_or_else(|| ErrorData::invalid_request("missing API token principal", None))?;

        let name = request.name.to_string();
        let arguments = request.arguments.clone();

        if self.tool_router.get(&name).is_none() {
            self.audit(&principal, &name, &arguments, "error", Some("unknown tool"))
                .await;
            return Err(ErrorData::invalid_params("tool not found", None));
        }
        if FIRMWARE_TOOLS.contains(&name.as_str()) && !principal.firmware_access {
            let detail = "token has no firmware access";
            self.audit(&principal, &name, &arguments, "denied", Some(detail))
                .await;
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Forbidden: this API token cannot call {name}. An administrator can create a token with firmware access in MotoManager settings."
            ))])
            .into());
        }
        if !self.is_read_only(&name) && !principal.scope.allows_write() {
            let detail = "token scope is read-only";
            self.audit(&principal, &name, &arguments, "denied", Some(detail))
                .await;
            return Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "Forbidden: this API token is read-only and cannot call {name}. Create a token with write scope in MotoManager settings to use write tools."
            ))])
            .into());
        }

        context.extensions.insert(principal.clone());
        let tcc = ToolCallContext::new(self, request, context);
        let response = self.tool_router.call(tcc).await;

        let (outcome, detail): (&str, Option<String>) = match &response {
            Ok(CallToolResponse::Complete(result)) if result.is_error == Some(true) => {
                let text = result
                    .content
                    .iter()
                    .find_map(|c| c.as_text().map(|t| t.text.clone()));
                ("error", text)
            }
            Ok(_) => ("ok", None),
            Err(e) => ("error", Some(e.message.to_string())),
        };
        self.audit(&principal, &name, &arguments, outcome, detail.as_deref())
            .await;
        response
    }
}
