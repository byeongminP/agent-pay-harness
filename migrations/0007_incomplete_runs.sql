ALTER TABLE runner.load_runs ADD COLUMN incomplete_runs bigint NOT NULL DEFAULT 0;

COMMENT ON COLUMN runner.load_runs.incomplete_runs IS
    'Runs that hit an infrastructure error or never completed. Excluded from per_scenario and every counter.';
