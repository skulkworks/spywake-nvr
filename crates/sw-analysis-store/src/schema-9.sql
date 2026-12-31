-- Schema 9: camera-side incident metadata.
-- `camera_kind` is the mapped camera event kind (`motion`, `person`, `vehicle`, `line_crossing`, `intrusion`) and
-- `topic` is the raw ONVIF topic string as sent by the camera; both are null for `object` and `motion` incidents.
ALTER TABLE incidents ADD COLUMN camera_kind TEXT;
ALTER TABLE incidents ADD COLUMN topic TEXT;
