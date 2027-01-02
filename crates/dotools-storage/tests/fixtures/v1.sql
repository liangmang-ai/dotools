-- Loaded on the frozen v1 schema in src/migrations/001_initial.sql (0f2f111).
INSERT INTO schema_migrations VALUES (1, '2026-12-30T12:00:00Z');
INSERT INTO history_entries(item_id, kind, title, target_json, last_used_at)
VALUES ('note', 'application', 'Notes', '{"target_kind":"application","app_id":"notes","path":"/Applications/Notes.app"}', '2026-12-31T12:00:00Z');

-- v1 filled in true even when only a named zone was supplied. A host in
-- New York consequently scheduled Shanghai 18:00 at 23:00Z instead of 10:00Z.
INSERT INTO reminders (id, title, schedule_json, status, missed_policy, revision, created_at, updated_at)
VALUES ('shanghai', 'Shanghai', '{"kind":"daily","hour":18,"minute":0,"timezone":"Asia/Shanghai","follow_current_timezone":true}',
        '"enabled"', '"deliver_on_wake"', 1, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z');
INSERT INTO reminder_occurrences (occurrence_id, reminder_id, definition_revision, scheduled_for, status, permission_status, updated_at)
VALUES ('shanghai-next', 'shanghai', 1, '2099-01-01T23:00:00Z', '"scheduled"', '"not_determined"', '2020-01-01T00:00:00Z');
