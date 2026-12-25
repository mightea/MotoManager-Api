# Battery telemetry (moto-monitor)

A moto-monitor board on the bike broadcasts battery values over Bluetooth
(BTHome v2). It cannot reach the server itself, so a **relay** that hears it
posts the decoded values here. Web and iOS read them back per motorcycle.

Relays:

| Relay | Credential | Status |
|---|---|---|
| Home Assistant (`docs/home-assistant/motomanager_battery.yaml`) | telemetry token | available |
| iOS app (once the battery monitor is turned on in its settings) | session | available |
| ESP32 gateway | telemetry token | planned |

## Telemetry tokens

`mmt_` + 48 hex characters, created under `POST /api/settings/telemetry-tokens`
(`{ "name": "Home Assistant" }`; the secret is in that response only),
listed with `GET`, revoked with `DELETE /api/settings/telemetry-tokens/{id}`.

A telemetry token is accepted by `POST /api/telemetry/battery` and nowhere
else: it cannot read anything, is not a session and does not work on `/mcp`.

## `POST /api/telemetry/battery`

`Authorization: Bearer <telemetry token or session token>`. At most 500
readings per request; rate-limited per client address (burst 120, then 1/s).

```json
{
  "readings": [
    {
      "monitor": "AA:BB:CC:DD:EE:FF",
      "name": "moto-monitor A941",
      "recordedAt": "2026-12-20T09:00:00Z",
      "voltage": 12.72,
      "stateOfCharge": 91,
      "temperature": 8.8,
      "crankMinimum": 10.2,
      "isRunning": false,
      "isCharging": false,
      "isLow": false,
      "isCold": false,
      "isOvervoltage": false,
      "rssi": -71,
      "firmwareVersion": "0.2.8",
      "source": "homeAssistant"
    }
  ]
}
```

- Only `monitor` (or `motorcycleId`, see below) is required. It is the id the relay knows the board by: its
  Bluetooth address (compared upper-case), or any name up to 64 characters.
- A reading with `voltage: null` (board unavailable) is skipped, not an error.
- `recordedAt` defaults to now; a time more than 10 minutes ahead is set to now.
- `crankMinimum` 0 means "no crank yet" and is stored as null.
- `source`: `homeAssistant`, `ios`, `gateway` or `other` (default).
- The same reading again is ignored, so retries are safe. A reading with
  another state (flags or crank minimum) in the same second is kept and
  stored one second later: Home Assistant can post twice for one broadcast.
- Several relays may report the same board. A reading within 30 seconds of a
  stored one that shows the same state (flags and crank minimum) counts as
  the same measurement and is dropped (`duplicates` in the answer); a change
  of state is always kept. So no relay needs to post more often than every
  30 seconds while nothing changes.
- A relay that cannot name the board sends `motorcycleId` instead of
  `monitor` (the iOS app: iOS hides Bluetooth addresses). The reading goes to
  the monitor assigned to that bike. If the bike has none, one is created
  with the identifier `bike:<id>`; when a board is assigned to the bike
  later, that stand-in's history moves to the board and it is removed.
- A monitor that is not known yet is created without a motorcycle.

Response: `{ "accepted": 1, "duplicates": 0, "skipped": 0 }`. Values out of
range give 400 for the whole request.

How often to post is the relay's choice. Suggested: every 15 minutes, and at
once when a flag or the crank minimum changes.

### Events

When a reading is newer than everything stored for the monitor, it is
compared with the previous one:

| Event | When |
|---|---|
| `crank` (with `voltage`) | `crankMinimum` changed |
| `rideStart` / `rideEnd` | `isRunning` changed |
| `chargeStart` / `chargeEnd` | "charging while not running" changed |

After an engine start the board reports "charging" until it recognises the
engine. So a `rideStart` removes a charge that began less than 3 minutes
before it: that was the alternator, not a charger.

## Reading

- `GET /api/battery-monitors`: all monitors of the user, each with `latest`.
- `PUT /api/battery-monitors/{id}`: `motorcycleId` (null = unassigned), `name`,
  `batteryType` (`leadAcid`, `agm`, `lifepo4`); only the keys sent change.
- `DELETE /api/battery-monitors/{id}`: the monitor and its history.
- `GET /api/motorcycles/{id}/battery?days=30` (1 to 730):
  `{ monitor, latest, days, readings, events }`. `readings` are averaged into
  about 600 buckets (`voltage`, `voltageMin`, `voltageMax`, `stateOfCharge`,
  `temperature`, `isRunning`, `isCharging`); `events` newest first, at most 200.
  `monitor` is null for a bike without one.

## Firmware images

Boards with MCUboot take a new firmware over Bluetooth; the server hands the images to the app.

| | |
|---|---|
| `GET /api/battery-firmware?hardware=0` | The published images, newest version first (any signed-in user). Admins add `includeDrafts=true` to see drafts. `hardware` is the board variant from the monitor's device info. |
| `POST /api/battery-firmware?hardware=0&fileName=…&notes=…&draft=true` | Admin only. Without `draft=true` the image is published at once. The body is the signed MCUboot image (`zephyr.signed.bin`); the version comes from its header. A version exists once per board variant (409 otherwise). |
| `GET /api/battery-firmware/installations` | Admin only. Which firmware the boards of all users run (see below). |
| `GET /api/battery-firmware/{id}/download` | The image as uploaded (any signed-in user; drafts for admins only). |
| `PUT /api/battery-firmware/{id}` | Admin only. `isPublished` publishes or withdraws, `notes` changes the text; only the keys sent change. |
| `POST /api/battery-firmware/uploads` | The image from an MCP client, with the single-use permit (`mmu_…`, 15 minutes) from `start_firmware_upload`. Stored as a draft. |
| `DELETE /api/battery-firmware/{id}` | Admin only. |

```bash
curl -X POST "https://moto-api.example.com/api/battery-firmware?hardware=0&notes=Fix&draft=true" \
  -H "Authorization: Bearer $ADMIN_SESSION" -H "Content-Type: application/octet-stream" \
  --data-binary @build/firmware/zephyr/zephyr.signed.bin
```

The entry carries the file's SHA-256 so a client can check its download.

### Changelog

`notes` says what is new in a version: up to 4000 characters of plain text, one
change per line starting with `- `. A line without the dash is a paragraph. The
app shows the notes of every version between the installed one and the newest.

### Installed versions

`PUT /api/motorcycles/{id}/battery/firmware` with
`{ "firmwareVersion": "0.2.10", "hardware": 0, "name": "moto-monitor A941" }`
(`hardware` and `name` optional) stores what the board on a bike runs. The iOS
app sends it after connecting and after an update, unless the user has
turned off passing values on. `firmwareVersion` in a reading does the same,
without the hardware. A report older than the stored one is ignored.

`GET /api/battery-firmware/installations` lists the boards of all users for
admins: `{ "installations": [{ monitorId, monitorName, userId, username,
userName, motorcycle, firmwareVersion, hardware, firmwareReportedAt, lastSeenAt,
latestVersion, updateAvailable }] }`. `latestVersion` is the newest published
image for that hardware; `updateAvailable` is null when it cannot be told.

### Signature

The board checks the signature in any case. Set `FIRMWARE_PUBLIC_KEY` so the
server does too and refuses images signed with another key, on upload and
again on publishing. Without it images are stored unchecked and listed with
`signatureVerified: false`. The value is the base64 line of the public key;
the private key never goes to the server:

```bash
openssl pkey -in ~/.keys/moto-monitor.pem -pubout | sed '/-----/d'
```

Several keys, separated by commas, cover a key change. An invalid value stops
the server from starting.

### Releasing

In the webapp: Admin › Monitor-Firmware. Over MCP: with a token that has
firmware access (see "MCP server" in the README).

1. Upload the image as a draft for its board variant, with its changelog.
2. Publish it. The app offers it to every board of that variant running an older version.
3. Withdraw it if something is wrong. Boards that have it keep it, so a fix needs a higher version.
