-- Firmware images for moto-monitor boards. An admin uploads a signed MCUboot
-- image; the apps list what fits a board and load it over Bluetooth. The
-- image is some hundred kilobytes and lives in the row, so it is part of
-- every backup.
CREATE TABLE batteryFirmware (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    -- The board variant from the monitor's device info (0 = DK with test board).
    hardware INTEGER NOT NULL DEFAULT 0,
    -- "major.minor.revision" from the image header.
    version TEXT NOT NULL,
    -- The same version as one number, for ordering.
    versionCode INTEGER NOT NULL,
    fileName TEXT,
    size INTEGER NOT NULL,
    -- SHA-256 of the file, lower-case hex.
    sha256 TEXT NOT NULL,
    notes TEXT,
    image BLOB NOT NULL,
    uploadedBy INTEGER REFERENCES users(id) ON DELETE SET NULL,
    createdAt TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE (hardware, version)
);
