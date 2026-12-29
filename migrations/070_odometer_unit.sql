-- Unit the bike's instrument counts in: "km" | "mi". Display and input only:
-- every stored distance (odo, tripDistance, odometerChanges readings, ...)
-- stays in kilometres. Clients convert at the edges.
ALTER TABLE motorcycles ADD COLUMN odometerUnit TEXT NOT NULL DEFAULT 'km';
