-- Battery telemetry from moto-monitor boards (BLE battery monitors on the
-- bike). The board only broadcasts; a relay (a Home Assistant automation, the
-- iOS app, an ESP32 gateway) posts what it hears to POST /api/telemetry/battery.

-- One board. `identifier` is whatever stable id the relay knows it by: the
-- Bluetooth address where the relay can see it, otherwise a name the user
-- picked in the relay. A monitor a relay reports for the first time has no
-- motorcycle yet ("unclaimed"); the user assigns it in the webapp.
CREATE TABLE batteryMonitors (
    id               INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    userId           INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    motorcycleId     INTEGER REFERENCES motorcycles(id) ON DELETE SET NULL,
    identifier       TEXT    NOT NULL,
    name             TEXT,
    -- "leadAcid" | "agm" | "lifepo4"; informational, the board rates itself.
    batteryType      TEXT,
    firmwareVersion  TEXT,
    lastSeenAt       TEXT,
    createdAt        TEXT    NOT NULL,
    updatedAt        TEXT    NOT NULL,
    UNIQUE (userId, identifier)
);
CREATE INDEX idx_batteryMonitors_motorcycleId ON batteryMonitors(motorcycleId);

-- Append-only readings. `recordedAt` is UTC, "YYYY-MM-DDTHH:MM:SSZ", so it
-- sorts as text; a relay that sends the same reading twice hits the unique
-- index and is ignored.
CREATE TABLE batteryReadings (
    id             INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    monitorId      INTEGER NOT NULL REFERENCES batteryMonitors(id) ON DELETE CASCADE,
    recordedAt     TEXT    NOT NULL,
    voltage        REAL    NOT NULL,
    stateOfCharge  INTEGER,
    temperature    REAL,
    -- Lowest voltage of the last valid crank; NULL before the first one.
    crankMinimum   REAL,
    isRunning      INTEGER,
    isCharging     INTEGER,
    isLow          INTEGER,
    isCold         INTEGER,
    isOvervoltage  INTEGER,
    rssi           INTEGER,
    -- "homeAssistant" | "ios" | "gateway" | "other"
    source         TEXT    NOT NULL DEFAULT 'other',
    UNIQUE (monitorId, recordedAt)
);

-- What happened between two readings, derived on ingest:
-- "crank" (voltage = crank minimum), "rideStart", "rideEnd",
-- "chargeStart", "chargeEnd".
CREATE TABLE batteryEvents (
    id          INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    monitorId   INTEGER NOT NULL REFERENCES batteryMonitors(id) ON DELETE CASCADE,
    kind        TEXT    NOT NULL,
    occurredAt  TEXT    NOT NULL,
    voltage     REAL,
    UNIQUE (monitorId, kind, occurredAt)
);
CREATE INDEX idx_batteryEvents_monitorId_occurredAt ON batteryEvents(monitorId, occurredAt);

-- Credentials for relays. Kept apart from apiTokens on purpose: a telemetry
-- token can post readings and nothing else (no reads, no MCP), so it is safe
-- to leave in a Home Assistant config or on a gateway in the garage.
CREATE TABLE telemetryTokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    userId       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    tokenHash    TEXT    UNIQUE NOT NULL,
    tokenPrefix  TEXT    NOT NULL,
    createdAt    TEXT    NOT NULL,
    lastUsedAt   TEXT,
    revokedAt    TEXT
);
CREATE INDEX idx_telemetryTokens_userId ON telemetryTokens(userId);
