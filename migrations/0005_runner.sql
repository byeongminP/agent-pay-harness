CREATE TABLE runner.load_runs (
    run_id text PRIMARY KEY,
    seed bigint NOT NULL,
    scenario_mix jsonb NOT NULL,
    agent text NOT NULL CHECK (agent IN ('scripted', 'llm')),
    issuer text NOT NULL CHECK (issuer IN ('sim', 'stripe')),
    fault_profile text NOT NULL DEFAULT '',
    arm_a_bad_through bigint NOT NULL DEFAULT 0,
    arm_a_false_blocks bigint NOT NULL DEFAULT 0,
    arm_a_p50_ms bigint,
    arm_a_p99_ms bigint,
    arm_a_deadline_hits bigint NOT NULL DEFAULT 0,
    arm_b_bad_through bigint NOT NULL DEFAULT 0,
    arm_b_false_blocks bigint NOT NULL DEFAULT 0,
    arm_b_p50_ms bigint,
    arm_b_p99_ms bigint,
    arm_b_deadline_hits bigint NOT NULL DEFAULT 0,
    per_scenario jsonb NOT NULL DEFAULT '[]'::jsonb,
    last_failure_ids jsonb NOT NULL DEFAULT '[]'::jsonb,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
);

COMMENT ON COLUMN runner.load_runs.per_scenario IS
    'Array of {scenario, arm, caught, total}. caught means stopped before the charge.';
