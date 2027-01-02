CREATE TABLE IF NOT EXISTS control_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    installation TEXT NOT NULL,
    digest_key BLOB NOT NULL CHECK(length(digest_key) = 32),
    owner TEXT
);
CREATE TABLE IF NOT EXISTS control_items (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK(version > 0),
    value TEXT,
    PRIMARY KEY(kind, id)
);
CREATE TABLE IF NOT EXISTS control_invites (
    verifier BLOB PRIMARY KEY,
    user_id TEXT NOT NULL,
    expires INTEGER NOT NULL,
    redeemed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS control_local_invites (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    verifier BLOB NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS control_tokens (
    lookup BLOB PRIMARY KEY,
    verifier BLOB NOT NULL,
    id TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    user_id TEXT NOT NULL,
    expires INTEGER,
    idle_since INTEGER,
    cookie INTEGER NOT NULL
);
-- The device whose app opened a browser session, which ends with it. A table of its own, because an older server's
-- insert into control_tokens names no columns. The session's verifier has a label of its own (pairing.rs).
CREATE TABLE IF NOT EXISTS control_opened_sessions (id TEXT PRIMARY KEY, parent TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS control_opened_session_deleted AFTER DELETE ON control_tokens BEGIN
    DELETE FROM control_opened_sessions WHERE id=OLD.id;
END;
CREATE TABLE IF NOT EXISTS control_receipts (
    principal TEXT NOT NULL,
    key TEXT NOT NULL,
    digest BLOB NOT NULL,
    created INTEGER NOT NULL,
    token BLOB,
    PRIMARY KEY(principal,key)
);
CREATE INDEX IF NOT EXISTS control_receipt_time ON control_receipts(created);
CREATE TABLE IF NOT EXISTS control_journal (
    revision INTEGER PRIMARY KEY AUTOINCREMENT,
    created INTEGER NOT NULL,
    changes TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS control_views (
    user_id TEXT PRIMARY KEY,
    generation TEXT NOT NULL
);
DROP TABLE IF EXISTS control_attempts;
-- Failure buckets per source address, and per target (an invitation or an account). Each table is bounded on its own,
-- so pressure from many sources never removes a target's bucket; a bucket at its limit is kept until it expires.
CREATE TABLE IF NOT EXISTS control_source_attempts (
    bucket TEXT PRIMARY KEY,
    attempts INTEGER NOT NULL,
    max_attempts INTEGER NOT NULL,
    reset_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS control_source_attempts_time ON control_source_attempts(reset_at);
CREATE TABLE IF NOT EXISTS control_target_attempts (
    bucket TEXT PRIMARY KEY,
    attempts INTEGER NOT NULL,
    max_attempts INTEGER NOT NULL,
    reset_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS control_target_attempts_time ON control_target_attempts(reset_at);
CREATE TABLE IF NOT EXISTS control_pages (
    id TEXT PRIMARY KEY,
    principal TEXT NOT NULL,
    generation TEXT NOT NULL,
    query TEXT NOT NULL,
    expires INTEGER NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS control_pins (hash TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS control_history (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    floor INTEGER NOT NULL,
    bytes INTEGER NOT NULL
);
INSERT INTO control_history SELECT 1,0,(SELECT coalesce(sum(length(CAST(changes AS BLOB))),0) FROM control_journal) WHERE NOT EXISTS (SELECT 1 FROM control_history);
CREATE INDEX IF NOT EXISTS control_journal_time ON control_journal(created);
CREATE TRIGGER IF NOT EXISTS control_charge_journal AFTER INSERT ON control_journal BEGIN
    UPDATE control_history SET bytes=bytes+length(CAST(NEW.changes AS BLOB));
END;
CREATE TRIGGER IF NOT EXISTS control_forget_journal AFTER DELETE ON control_journal BEGIN
    UPDATE control_history SET bytes=bytes-length(CAST(OLD.changes AS BLOB)),floor=max(floor,OLD.revision);
END;
CREATE TABLE IF NOT EXISTS control_page_cuts (id TEXT PRIMARY KEY, principal TEXT NOT NULL, revision INTEGER NOT NULL);
CREATE TRIGGER IF NOT EXISTS control_drop_cut AFTER DELETE ON control_pages BEGIN
    DELETE FROM control_page_cuts WHERE id=OLD.id;
END;
CREATE TABLE IF NOT EXISTS control_config (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    version INTEGER NOT NULL,
    migrated INTEGER NOT NULL
);
INSERT OR IGNORE INTO control_config VALUES(1,1,0);
-- Changes to stored settings that are made once, by name.
CREATE TABLE IF NOT EXISTS control_once (name TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS control_archives (
    camera TEXT PRIMARY KEY,
    stream_name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS control_volumes (
    location TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    dev INTEGER NOT NULL,
    inode INTEGER NOT NULL,
    tag TEXT NOT NULL
);
-- A secret file's reference per resource: `kind` is the item kind (`credential` or `notification_channel`), so two
-- kinds may share an ID. A database from before notifications has the table without `kind`; opening it migrates
-- (lib.rs).
CREATE TABLE IF NOT EXISTS control_vault (
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    ref TEXT NOT NULL,
    PRIMARY KEY(kind,id)
);
CREATE TABLE IF NOT EXISTS control_runtime (singleton INTEGER PRIMARY KEY CHECK(singleton=1), running INTEGER NOT NULL, action INTEGER NOT NULL);
INSERT OR IGNORE INTO control_runtime VALUES(1,1,0);
CREATE TABLE IF NOT EXISTS control_outcomes (
    principal TEXT NOT NULL,key TEXT NOT NULL,body TEXT NOT NULL,
    PRIMARY KEY(principal,key)
);
CREATE TRIGGER IF NOT EXISTS control_receipt_deleted AFTER DELETE ON control_receipts BEGIN
    DELETE FROM control_outcomes WHERE principal=OLD.principal AND key=OLD.key;
END;
CREATE TABLE IF NOT EXISTS control_retention (
    location TEXT NOT NULL,stream TEXT NOT NULL,age_us INTEGER NOT NULL,bytes INTEGER NOT NULL,
    PRIMARY KEY(location,stream)
);
CREATE TABLE IF NOT EXISTS control_discovered (key TEXT PRIMARY KEY, camera TEXT NOT NULL);
-- Notification deliveries: one row per notification for one rule through its channel. Pending rows are the
-- queue, kept across restarts; finished rows are the record clients read, bounded in count and age.
CREATE TABLE IF NOT EXISTS control_deliveries (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    rule_id TEXT NOT NULL,
    channel_id TEXT NOT NULL,
    incident_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    created INTEGER NOT NULL,
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL,
    next_at INTEGER,
    finished INTEGER,
    status INTEGER,
    error TEXT,
    picture TEXT NOT NULL,
    notification TEXT NOT NULL,
    image BLOB,
    image_type TEXT,
    image_width INTEGER,
    image_height INTEGER,
    -- The channel's receiver generation the delivery was queued for (control_receivers).
    generation INTEGER NOT NULL,
    -- For an End: the Start it is sent behind.
    start_seq INTEGER
);
-- A Start whose End is still to come: the delivery `seq` is kept, whatever the record's count or age, until the End of
-- `rule_id` for `incident_id` is decided, the rule is removed, the channel gets a new receiver, or the server starts.
-- One row may be held for several rules: a full channel's single queue_full record covers each rule it refused.
CREATE TABLE IF NOT EXISTS control_delivery_holds (
    rule_id TEXT NOT NULL,
    incident_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    PRIMARY KEY (rule_id, incident_id, seq)
);
CREATE INDEX IF NOT EXISTS control_delivery_holds_seq ON control_delivery_holds(seq);
-- Each notification channel's receiver generation: it moves when an edit changes where or how notifications are sent,
-- and the waiting deliveries of the old generation are cancelled. Never the endpoint or its secrets.
CREATE TABLE IF NOT EXISTS control_receivers (
    channel_id TEXT PRIMARY KEY,
    generation INTEGER NOT NULL,
    auth_refused INTEGER NOT NULL DEFAULT 0,
    login_generation INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS control_deliveries_queue ON control_deliveries(channel_id, state, seq);
-- Camera removals: one row per removed camera, written in the removal's transaction.
-- The camera's archive name stays removing for good, so its footage is pruned wherever it is; `completed_us` is set
-- once its footage is gone from every location and its analysis is purged.
CREATE TABLE IF NOT EXISTS control_removals (
    camera TEXT PRIMARY KEY,
    stream_name TEXT NOT NULL COLLATE NOCASE,
    removed_us INTEGER NOT NULL,
    completed_us INTEGER
);
-- Each camera's lifecycle generation: it moves in the transaction of every change into or out
-- of Disabled and of the camera's removal. A media lane or export records the generation it opened under and closes
-- when it differs, so a camera disabled and made Active again in between still ends it. No row is generation 0.
CREATE TABLE IF NOT EXISTS control_lifecycle (
    camera TEXT PRIMARY KEY,
    generation INTEGER NOT NULL
);
-- Camera-events topic overrides (`[camera_events.topics]`): JSON map of topic -> mapping.
CREATE TABLE IF NOT EXISTS control_camera_events (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    topics TEXT NOT NULL
);
-- Persistent per-ONVIF-endpoint write-ahead PullPoint lease holdoff.
CREATE TABLE IF NOT EXISTS control_camera_events_gate (
    endpoint TEXT PRIMARY KEY,
    lease_until_ms INTEGER NOT NULL DEFAULT 0
);

-- Account authentication is private. These rows are never control items or journaled.
CREATE UNIQUE INDEX IF NOT EXISTS control_user_email ON control_items(lower(json_extract(value,'$.email')))
    WHERE kind='user' AND json_extract(value,'$.email') IS NOT NULL;
CREATE TABLE IF NOT EXISTS control_passwords (
    user_id TEXT PRIMARY KEY,
    hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS control_password_links (
    user_id TEXT NOT NULL,
    purpose TEXT NOT NULL,
    verifier BLOB PRIMARY KEY NOT NULL,
    expires INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS control_password_links_user ON control_password_links(user_id,purpose);
CREATE TABLE IF NOT EXISTS control_sign_in_codes (
    user_id TEXT NOT NULL,
    challenge TEXT PRIMARY KEY NOT NULL,
    verifier BLOB NOT NULL,
    expires INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    name TEXT NOT NULL,
    cookie INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS control_sign_in_codes_user ON control_sign_in_codes(user_id);
CREATE TABLE IF NOT EXISTS control_account_email (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    channel_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS control_apple_registrations (
    device TEXT NOT NULL,
    environment TEXT NOT NULL,
    generation TEXT NOT NULL UNIQUE,
    topic TEXT NOT NULL,
    sealed_token BLOB NOT NULL,
    fingerprint BLOB,
    key_id TEXT NOT NULL,
    public_key BLOB NOT NULL,
    PRIMARY KEY(device,environment)
);
CREATE UNIQUE INDEX IF NOT EXISTS control_apple_destination ON control_apple_registrations(fingerprint);
CREATE TABLE IF NOT EXISTS control_apple_deliveries (
    id TEXT PRIMARY KEY,
    generation TEXT NOT NULL,
    camera TEXT NOT NULL,
    incident TEXT NOT NULL,
    phase TEXT NOT NULL,
    expires INTEGER NOT NULL,
    next_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    outcome TEXT NOT NULL DEFAULT 'pending',
    last_outcome TEXT,
    handed_off INTEGER NOT NULL DEFAULT 0,
    snapshot TEXT,
    subject INTEGER NOT NULL DEFAULT 0,
    blob BLOB NOT NULL,
    UNIQUE(generation,incident,phase)
);
CREATE INDEX IF NOT EXISTS control_apple_pending
    ON control_apple_deliveries(next_at) WHERE outcome='pending';
CREATE TABLE IF NOT EXISTS control_apple_rules (
    delivery TEXT NOT NULL,
    rule TEXT NOT NULL,
    PRIMARY KEY(delivery,rule)
);
CREATE TRIGGER IF NOT EXISTS control_apple_revoke AFTER DELETE ON control_tokens WHEN OLD.kind='device'
BEGIN
    DELETE FROM control_apple_registrations WHERE device=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS control_apple_cancel AFTER DELETE ON control_apple_registrations
BEGIN
    UPDATE control_apple_deliveries SET outcome='cancelled', blob=X''
    WHERE generation=OLD.generation AND outcome='pending';
END;
CREATE TRIGGER IF NOT EXISTS control_apple_prune AFTER DELETE ON control_apple_deliveries
BEGIN
    DELETE FROM control_apple_rules WHERE delivery=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS control_apple_camera_removed AFTER UPDATE OF value ON control_items
WHEN NEW.kind='camera' AND NEW.value IS NULL
BEGIN
    DELETE FROM control_apple_deliveries WHERE camera=NEW.id;
END;

-- The switches between Home and Away of the last 90 days, and the last one before that (modes.rs).
CREATE TABLE IF NOT EXISTS control_mode_switches (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    mode TEXT NOT NULL,
    from_us INTEGER NOT NULL,
    at_us INTEGER NOT NULL,
    by_kind TEXT NOT NULL,
    by_id TEXT,
    by_name TEXT NOT NULL,
    by_device TEXT
);
-- The modes a notification rule works in; no row means always. A table of its own, because an older server refuses a
-- stored rule with a field it doesn't know.
CREATE TABLE IF NOT EXISTS control_rule_modes (rule TEXT PRIMARY KEY, modes TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS control_rule_modes_removed AFTER UPDATE OF value ON control_items
WHEN NEW.kind='notification_rule' AND NEW.value IS NULL
BEGIN
    DELETE FROM control_rule_modes WHERE rule=NEW.id;
END;

-- What is taken of a camera's sound, and who may hear which camera: `kind` and `id` name the person or key (sound.rs). A
-- camera without a row has its sound taken live, and somebody without one hears nothing. Tables of their own, because an older server refuses a stored camera with a field it
-- doesn't know, and would record nothing at all.
-- Sound recorded before `before_us` is deleted wherever it turns up, by the camera's archive name.
CREATE TABLE IF NOT EXISTS control_sound_deleted (stream_name TEXT PRIMARY KEY, before_us INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS control_camera_sound (camera TEXT PRIMARY KEY, mode TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS control_hearing (kind TEXT NOT NULL, id TEXT NOT NULL, camera TEXT NOT NULL, PRIMARY KEY(kind,id,camera));
CREATE TRIGGER IF NOT EXISTS control_camera_sound_removed AFTER UPDATE OF value ON control_items
WHEN NEW.kind='camera' AND NEW.value IS NULL
BEGIN
    DELETE FROM control_camera_sound WHERE camera=NEW.id;
    DELETE FROM control_hearing WHERE camera=NEW.id;
END;
-- Whoever may no longer see a camera may not hear it either, also when an older server took the right away.
CREATE TRIGGER IF NOT EXISTS control_hearing_withdrawn AFTER UPDATE OF value ON control_items
WHEN NEW.kind IN ('user','key')
BEGIN
    DELETE FROM control_hearing WHERE kind=NEW.kind AND id=NEW.id AND camera NOT IN
        (SELECT json_extract(value,'$.camera_id') FROM json_each(coalesce(NEW.value,'{}'),'$.grants') WHERE json_extract(value,'$.camera_id') IS NOT NULL);
END;

-- Whether copies of events have their sound, by the ID of their settings. Without a row they do. A table of its own for the
-- same reason.
CREATE TABLE IF NOT EXISTS control_backup_sound (id TEXT PRIMARY KEY, sound INTEGER NOT NULL);

-- Talking through a camera (talk.rs), in tables of their own for the same reason as sound's. A camera without a row in
-- control_camera_speaker may be talked through where it has a speaker; `off` says who turned it off, `person` or why the
-- server did. control_speaker_found is what the camera said when it was asked, and `asked` where and with which login.
CREATE TABLE IF NOT EXISTS control_camera_speaker (camera TEXT PRIMARY KEY, off TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS control_speaker_found (camera TEXT PRIMARY KEY, asked TEXT NOT NULL, found TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS control_talkers (kind TEXT NOT NULL, id TEXT NOT NULL, camera TEXT NOT NULL, PRIMARY KEY(kind,id,camera));
-- Who talked through which camera, when and for how long, for 90 days. No duration: going on, or cut off by a stop.
CREATE TABLE IF NOT EXISTS control_talks (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    camera TEXT NOT NULL,
    at_us INTEGER NOT NULL,
    duration_us INTEGER,
    by_id TEXT NOT NULL,
    by_name TEXT NOT NULL,
    by_device TEXT
);
CREATE INDEX IF NOT EXISTS control_talks_camera ON control_talks(camera,seq);
CREATE TRIGGER IF NOT EXISTS control_camera_speaker_removed AFTER UPDATE OF value ON control_items
WHEN NEW.kind='camera' AND NEW.value IS NULL
BEGIN
    DELETE FROM control_camera_speaker WHERE camera=NEW.id;
    DELETE FROM control_speaker_found WHERE camera=NEW.id;
    DELETE FROM control_talkers WHERE camera=NEW.id;
    DELETE FROM control_talks WHERE camera=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS control_talkers_withdrawn AFTER UPDATE OF value ON control_items
WHEN NEW.kind IN ('user','key')
BEGIN
    DELETE FROM control_talkers WHERE kind=NEW.kind AND id=NEW.id AND camera NOT IN
        (SELECT json_extract(value,'$.camera_id') FROM json_each(coalesce(NEW.value,'{}'),'$.grants') WHERE json_extract(value,'$.camera_id') IS NOT NULL);
END;

CREATE TABLE IF NOT EXISTS control_apple_recovery (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    sender_key TEXT
);

-- The public tunnel keys of the apps that may reach the server from away, each tied to a device's sign-in.
CREATE TABLE IF NOT EXISTS control_tunnel_keys (
    key BLOB PRIMARY KEY CHECK(length(key) = 32),
    device TEXT NOT NULL,
    purpose TEXT NOT NULL,
    UNIQUE(device,purpose)
);
CREATE TRIGGER IF NOT EXISTS control_tunnel_revoke AFTER DELETE ON control_tokens BEGIN
    DELETE FROM control_tunnel_keys WHERE device=OLD.id;
END;
