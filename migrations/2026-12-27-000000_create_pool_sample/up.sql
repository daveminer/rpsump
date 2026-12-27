-- One row a minute while the pool controller is connected.
CREATE TABLE "pool_sample" (
  "id" INTEGER PRIMARY KEY NOT NULL,
  "created_at" DATETIME NOT NULL,
  -- NULL when the controller was silent or its mode unclear.
  "mode" TEXT,
  -- The active body's temperature. NULL unless water was moving.
  "water_f" FLOAT,
  "air_f" FLOAT,
  -- Whether the pump was moving water: Filter on and a speed selected.
  "pump_running" BOOLEAN NOT NULL,
  "pump_speed" TEXT NOT NULL,
  -- Whether the heater relay was closed. The heater may still have been idle.
  "heater_on" BOOLEAN NOT NULL
);

CREATE INDEX idx_pool_sample_on_created_at ON "pool_sample" ("created_at");
