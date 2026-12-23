-- What a board reported about itself: its hardware variant (from the device
-- info) and when its firmware version was last reported. Both stay NULL until
-- a relay that knows them reports.
ALTER TABLE batteryMonitors ADD COLUMN hardware INTEGER;
ALTER TABLE batteryMonitors ADD COLUMN firmwareReportedAt TEXT;
