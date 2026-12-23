-- Release control for moto-monitor firmware. NULL publishedAt = draft, which
-- only admins see. Images uploaded before this were offered to everyone at
-- once, so they stay published.
ALTER TABLE batteryFirmware ADD COLUMN publishedAt TEXT;
UPDATE batteryFirmware SET publishedAt = createdAt;
-- 1 when the server checked the image against FIRMWARE_PUBLIC_KEY.
ALTER TABLE batteryFirmware ADD COLUMN signatureVerified INTEGER NOT NULL DEFAULT 0;

-- Lets an MCP token manage firmware. Separate from the scope and off by
-- default, so no existing token gains anything; it only counts while the
-- token's user is an admin.
ALTER TABLE apiTokens ADD COLUMN firmwareAccess INTEGER NOT NULL DEFAULT 0;
ALTER TABLE oauthAuthorizationCodes ADD COLUMN firmwareAccess INTEGER NOT NULL DEFAULT 0;

-- Single-use upload permits an MCP client gets from start_firmware_upload: an
-- image is too big for a tool argument, so it is sent over HTTP instead.
CREATE TABLE batteryFirmwareUploads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    secretHash TEXT UNIQUE NOT NULL,
    userId INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    apiTokenId INTEGER NOT NULL REFERENCES apiTokens(id) ON DELETE CASCADE,
    hardware INTEGER NOT NULL,
    notes TEXT,
    expiresAt TEXT NOT NULL,
    usedAt TEXT
);
