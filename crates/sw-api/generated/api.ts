// Generated from sw-api Rust schemas. Regenerate with the generate example.

export type AccountEmailSender = {
  channel_id?: (Id | null);
};

export type Activity = {
  cameras: Array<CameraActivity>;
  resolution_us: Uint;
  start_us: TimeUs;
};

export type ActivityBucket = {
  active_us: Uint;
  by_class: Record<string, Uint>;
  by_type?: Record<string, Uint> | null;
  count: Uint;
  motion_us: Uint;
};

export type ActivityDay = {
  by_camera: Record<string, Uint>;
  by_class: Record<string, Uint>;
  by_type?: Record<string, Uint> | null;
  count: Uint;
  date: string;
  end_us: TimeUs;
  start_us: TimeUs;
};

export type ActivityDays = {
  days: Array<ActivityDay>;
  tz: string;
};

export type ActivityDaysQuery = {
  area?: string | null;
  cameras?: string | null;
  classes?: string | null;
  from: string;
  kinds?: string | null;
  to: string;
  tz?: string | null;
  zones?: string | null;
};

export type ActivityQuery = {
  area?: string | null;
  cameras?: string | null;
  classes?: string | null;
  end_us: TimeUs;
  kinds?: string | null;
  resolution_us: Uint;
  start_us: TimeUs;
  zones?: string | null;
};

export type AddCandidates = {
  candidates: Array<Id>;
  credential_id?: (Id | null);
  login?: (EnteredLogin | null);
  rtsp_ports?: Array<RtspApproval>;
};

export type AddedCamera = {
  camera_id?: (Id | null);
  camera_name?: string | null;
  candidate_id: Id;
  error?: (ApiError | null);
  rtsp_port?: number | null;
};

export type AnalysisHealth = {
  delay_p95_us?: (Uint | null);
  detector?: (DetectorPlace | null);
  dropped_writes: Uint;
  failed_update?: string | null;
  model?: string | null;
  runs_per_s: number;
  since_us: TimeUs;
  slowed?: (SlowedDetection | null);
  state: string;
};

export type AnalysisSettings = {
  defaults: CameraAnalysisValues;
  detector: DetectorSetting;
  models?: Array<InstalledModel>;
  preview_max_bytes?: Uint;
  search?: SearchSetting;
  timed_stills_max_bytes?: Uint;
};

export type AnalysisWriteQuery = {
  fields?: string | null;
};

export type ApiError = {
  code: string;
  current_version?: (Version | null);
  field?: string | null;
  message: string;
  reason?: string | null;
};

export type AppleDevices = {
  account_ids: Array<Id>;
  send_end?: boolean;
};

export type ApplePushEnvironment = ("development" | "production");

export type ApplePushRegistration = {
  generation: Id;
  relay_ready?: boolean;
  sender_key: string;
  sender_recovered?: boolean;
};

export type ApplePushTap = {
  camera_id: Id;
  incident_id: Id;
};

export type Backup = {
  analysis?: (PutAnalysisSettings | null);
  camera_analysis?: Record<string, PutCameraAnalysis>;
  camera_events?: (CameraEventsConfig | null);
  camera_order?: Array<Id> | null;
  cameras: Record<string, Camera>;
  credentials: Record<string, Credential>;
  defaults: Profiles_for_Array_of_ReadSetting;
  masks?: Record<string, PutMask>;
  schema_version: 0 | 1 | 2;
  storage: Record<string, Storage>;
  templates: Record<string, Template>;
  viewing?: (Viewing | null);
  zones?: Record<string, PutZone>;
};

export type BackupCredential = {
  name: string;
  username: string;
};

export type BackupKey = {
  key: string;
};

export type BackupKeyMade = {
  made_us: TimeUs;
};

export type BackupPlace = {
  enabled: boolean;
  kind: string;
  name: string;
  settings: BackupPlaceSettings;
};

export type BackupPlaceSettings = {
  access_key_id?: string | null;
  bucket?: string | null;
  credential_set?: boolean | null;
  directory?: string | null;
  endpoint?: string | null;
  keep_days?: number | null;
  region?: string | null;
  upload_limit_bps?: (Uint | null);
  video?: (BackupVideo | null);
};

export type BackupPlaceStatus = {
  can_lift_lock?: boolean | null;
  cleared_early: boolean;
  error?: string | null;
  error_detail?: string | null;
  failing_since_us?: (TimeUs | null);
  folder?: string | null;
  free_bytes?: (Uint | null);
  id: Id;
  last_camera_id?: (Id | null);
  last_copy_us?: (TimeUs | null);
  lock?: string | null;
  lock_refusal?: string | null;
  missed_events: Uint;
  missed_last_us?: (TimeUs | null);
  next_try_us?: (TimeUs | null);
  oldest_copy_us?: (TimeUs | null);
  oldest_lost_us?: (TimeUs | null);
  partial_events?: (Uint | null);
  state: string;
  stored_bytes: Uint;
  stored_events: Uint;
  unlocked_events?: (Uint | null);
  waiting_bytes?: (Uint | null);
  waiting_events: Uint;
  waiting_since_us?: (TimeUs | null);
};

export type BackupPlaceTest = {
  can_add: boolean;
  can_delete: boolean;
  can_lift_lock: boolean;
  can_read: boolean;
  clears_copies?: boolean | null;
  detail?: string | null;
  error?: string | null;
  lock: string;
  lock_refusal?: string | null;
  upload_bps?: (Uint | null);
};

export type BackupSettings = {
  cameras: Array<Id>;
  classes: Array<number>;
  left_objects: boolean;
  motion: boolean;
  sound?: boolean;
};

export type BackupStatus = {
  key_made_us?: (TimeUs | null);
  places: Array<BackupPlaceStatus>;
};

export type BackupVideo = ("full" | "small");

export type BitrateMode = ("cbr" | "vbr");

export type BoxLabels = ("class" | "class_confidence");

export type BrowserTicket = {
  expires_us: TimeUs;
  ticket: string;
};

export type Camera = {
  camera_events?: (CameraEventsMode | null);
  credential_id?: (Id | null);
  enabled: boolean;
  endpoints: Profiles_for_Nullable_String;
  management?: (Management | null);
  name: string;
  settings: Profiles_for_Array_of_ReadSetting;
  sound?: string | null;
  speaker?: string | null;
  state?: (CameraState | null);
  template_id?: (Id | null);
  text_overlays?: Array<TextOverlay> | null;
  text_overlays_follow_defaults?: boolean | null;
};

export type CameraActivity = {
  buckets: Array<ActivityBucket>;
  camera_id: Id;
};

export type CameraAnalysis = Record<string, unknown>;

export type CameraAnalysisValues = {
  detail_tiles?: number;
  detected_by?: string;
  display_aspect?: string | null;
  duplicate_contained: number;
  duplicate_iou: number;
  enabled: boolean;
  mask_overlays: boolean;
  min_confidence?: number;
  motion_notifies: boolean;
  motion_records: boolean;
  overlay_view: string;
  preview: boolean;
  preview_every_us?: Uint;
  record_classes?: Array<number> | null;
  schedule: string;
  source: string;
  strong_confidence?: number;
};

export type CameraDetectionHealth = {
  last_detection_us?: (TimeUs | null);
  offered?: boolean | null;
  state: string;
  unknown: Uint;
};

export type CameraEventTopicMapping = (string | CameraEventTopicRule);

export type CameraEventTopicRule = {
  item?: string | null;
  kind: string;
};

export type CameraEventsConfig = {
  topics?: Record<string, CameraEventTopicMapping>;
};

export type CameraEventsHealth = {
  error?: string | null;
  state: CameraEventsHealthState;
};

export type CameraEventsHealthState = ("off" | "ok" | "not_supported" | "auth_failed" | "retrying");

export type CameraEventsMode = ("off" | "observe" | "incidents" | "hint");

export type CameraItemsQuery = {
  camera_id?: (Id | null);
  cursor?: string | null;
  limit?: number | null;
};

export type CameraListQuery = {
  cursor?: string | null;
  limit?: number | null;
  state?: string | null;
};

export type CameraMatch = ("key" | "address");

export type CameraOrder = {
  camera_ids: Array<Id>;
};

export type CameraState = ("active" | "hidden" | "disabled");

export type CameraTrack = {
  analysis_run_id?: (Id | null);
  attributes?: Record<string, string>;
  camera_id: Id;
  class: number;
  confirmed_us?: (TimeUs | null);
  end_reason?: string | null;
  end_us?: (TimeUs | null);
  id: Id;
  last_us: TimeUs;
  max_confidence: number;
  model_version?: string | null;
  moved_us?: (TimeUs | null);
  predecessor_id?: (Id | null);
  samples?: Array<CameraTrackSample> | null;
  start_us: TimeUs;
  stationary_since_us?: (TimeUs | null);
  successor_id?: (Id | null);
  zone_ids?: Array<Id>;
};

export type CameraTrackSample = [TimeUs, number, number, number, number, number, (0 | 1)?];

export type CameraTracks = {
  camera_id: Id;
  end_us: TimeUs;
  start_us: TimeUs;
  tracks: Array<CameraTrack>;
};

export type CameraTracksQuery = {
  end_us: TimeUs;
  samples?: boolean | null;
  start_us: TimeUs;
  still?: boolean | null;
};

export type Candidate = {
  address: string;
  camera_id?: (Id | null);
  camera_match?: (CameraMatch | null);
  camera_name?: string | null;
  endpoints: Profiles_for_Nullable_String;
  id: Id;
  make?: string | null;
  management?: (Management | null);
  methods: Array<DiscoveryMethod>;
  model?: string | null;
  warnings: Array<string>;
};

export type Catalog = {
  enabled: boolean;
  name: string;
  retired?: boolean;
  sound?: string | null;
  state?: CameraState;
  talk?: boolean | null;
  text_overlays?: Array<TextOverlay> | null;
};

export type Change = ({
  entry: Entry;
  op: "upsert";
} | {
  id: Id;
  kind: string;
  op: "remove";
});

export type ChannelHeader = {
  name: string;
  value: string;
};

export type ChannelSettings = {
  application_token?: string | null;
  device?: string | null;
  email?: (EmailSettings | null);
  headers?: Array<ChannelHeader> | null;
  mqtt?: (MqttSettings | null);
  priority?: number | null;
  server?: string | null;
  signing_secret?: string | null;
  token?: string | null;
  topic?: string | null;
  url?: string | null;
  user_key?: string | null;
};

export type ChannelTest = {
};

export type ChannelTestResult = {
  delivered: boolean;
  error?: string | null;
  status?: number | null;
};

export type ChannelType = ("email" | "webhook" | "ntfy" | "pushover" | "mqtt");

export type ClipLink = {
  camera_id: Id;
  camera_name: string;
  days: number;
  end_us: TimeUs;
  id: Id;
  last_opened_at_us?: TimeUs;
  link?: string;
  made_at_us: TimeUs;
  made_by?: string;
  mine: boolean;
  opened: Uint;
  original_ready: boolean;
  plays_everywhere: boolean;
  problem?: ClipLinkProblem;
  sent_bytes: Uint;
  sound?: boolean;
  start_us: TimeUs;
  state: ClipLinkState;
  stops_at_us?: TimeUs;
  total_bytes: Uint;
};

export type ClipLinkProblem = {
  code: string;
  message: string;
};

export type ClipLinkState = ("preparing" | "uploading" | "ready" | "failed");

export type ClipLinks = {
  links: Array<ClipLink>;
};

export type ClockOffset = number;

export type Codec = ("avc" | "hevc");

export type CompletePassword = {
  name: string;
  password: string;
  token: string;
};

export type Compute = "gpu" | "ane" | "all";

export type ConfigurationQuery = {
  schema?: number | null;
};

export type ConfirmBackupKey = {
  last: string;
};

export type ConnectionDescriptor = {
  direct_origin: string;
  direct_spki_sha256: Array<SpkiSha256>;
  named?: NamedConnection;
  peer?: PeerConnection;
};

export type CopySettings = {
  sections: Array<Section>;
  source: PutTarget;
  targets: Array<PutTarget>;
};

export type CoverageSummary = {
  end_us: TimeUs;
  items: Array<StreamCoverage>;
  resolution_us: Uint;
  start_us: TimeUs;
};

export type CoverageSummaryQuery = {
  cameras: string;
  end_us: TimeUs;
  resolution_us: Uint;
  start_us: TimeUs;
  streams?: string | null;
};

export type Credential = {
  name: string;
  username: string;
};

export type DataImages = {
  free_bytes?: (Uint | null);
  images_bytes?: (Uint | null);
  mounted: boolean;
  used_bytes?: (Uint | null);
  volume_id?: string | null;
};

export type Deleted = {
  id: Id;
  version: Version;
};

export type DeliveriesQuery = {
  channel_id?: (Id | null);
  limit?: number | null;
  rule_id?: (Id | null);
};

export type Delivery = ("bearer" | "cookie");

export type DeliveryState = ("pending" | "delivered" | "failed");

export type DetectorPlace = {
  name?: string | null;
  on: string;
  reason?: string | null;
};

export type DetectorSetting = {
  compute: Compute;
  model?: string | null;
};

export type Direction = ("forward" | "backward");

export type Discover = {
  methods: Array<DiscoveryMethod>;
};

export type Discovery = {
  candidates: Array<Candidate>;
  expires_us: TimeUs;
  state: JobState;
};

export type DiscoveryMethod = ("onvif" | "bonjour" | "subnet");

export type DownWatch = {
  addresses: Array<DownWatchAddress>;
  enabled: boolean;
  offered: boolean;
  problem?: DownWatchProblem;
  version: Version;
};

export type DownWatchAddress = {
  address: string;
  state?: DownWatchState;
};

export type DownWatchProblem = ("needs_plus" | "unreachable" | "switched_off");

export type DownWatchState = ("confirmed" | "waiting" | "not_sent");

export type EffectiveAnalysis = {
  analysis_version: Version;
  camera_analysis_version: Version;
  camera_id: Id;
  sources: Record<string, string>;
  values: CameraAnalysisValues;
};

export type EffectivePolicy = {
  camera_version: Version;
  defaults_version: Version;
  template_version?: (Version | null);
  values: Profiles_for_Array_of_EffectiveSetting;
};

export type EffectiveSetting = {
  setting: ReadSetting;
  source: Origin;
  source_id: Id;
};

export type EmailSettings = ({
  account: string;
  app_password?: string | null;
  host: string;
  method: "smtp";
  port: number;
  security: SmtpSecurity;
  to?: string | null;
} | {
  api_key?: string | null;
  from: string;
  method: "resend";
  to: string;
} | {
  api_key?: string | null;
  from: string;
  method: "postmark";
  to: string;
} | {
  api_key?: string | null;
  domain: string;
  from: string;
  method: "mailgun";
  region: MailgunRegion;
  to: string;
});

export type EmailView = ({
  account: string;
  credential_set: boolean;
  host: string;
  method: "smtp";
  port: number;
  security: SmtpSecurity;
  to?: string | null;
} | {
  credential_set: boolean;
  from: string;
  method: "resend";
  to: string;
} | {
  credential_set: boolean;
  from: string;
  method: "postmark";
  to: string;
} | {
  credential_set: boolean;
  domain: string;
  from: string;
  method: "mailgun";
  region: MailgunRegion;
  to: string;
});

export type EnhancedQuery = {
  at_us: TimeUs;
  h: number;
  shown_width?: number | null;
  w: number;
  x: number;
  y: number;
};

export type EnteredLogin = {
  password: string;
  username: string;
};

export type Entry = {
  id: Id;
  resource: Resource;
  version: Version;
};

export type Event = ({
  changes: Array<Change>;
  generation: Id;
  previous: Uint;
  revision: Uint;
  type: "transaction";
} | {
  reason: string;
  type: "reset";
});

export type EventCount = {
  at_least: boolean;
  count?: (Uint | null);
  first_us?: (TimeUs | null);
  last_us?: (TimeUs | null);
};

export type ExportGaps = ("skip");

export type ExportQuery = {
  end_us: TimeUs;
  gaps?: (ExportGaps | null);
  sound?: number | null;
  start_us: TimeUs;
  stream: Profile;
};

export type FieldPreview = {
  current?: (ReadSetting | null);
  requested: ReadSetting;
  supported: boolean;
};

export type Footage = {
  main?: (StreamFootage | null);
  sub?: (StreamFootage | null);
};

export type FootageCount = {
  at_least: boolean;
  bytes: Uint;
  first_us?: (TimeUs | null);
  last_us?: (TimeUs | null);
  locations: Array<LocationCount>;
  quarantined: Uint;
  recorded_us: Uint;
};

export type ForgotPassword = {
  email: string;
};

export type FoundLater = {
  at_us: TimeUs;
  model: string;
};

export type Grant = {
  camera_id: Id;
  live: boolean;
  playback: boolean;
  sound?: boolean;
  talk?: boolean;
};

export type Health = {
  analysis?: (AnalysisHealth | null);
  camera_detection?: (CameraDetectionHealth | null);
  camera_events?: (CameraEventsHealth | null);
  capabilities: Array<string>;
  clock_offset_us?: (ClockOffset | null);
  speaker?: (SpeakerHealth | null);
  streams: Profiles_for_StreamHealth;
};

export type HouseMode = ("home" | "away");

export type Id = string;

export type ImportBlocker = {
  code: ImportBlockerCode;
  id: Id;
  kind: ImportItemKind;
  message: string;
  name: string;
};

export type ImportBlockerCode = ("use_remove_action" | "retired_id" | "images_offline" | "conflict" | "archive_unmapped" | "removal_in_progress" | "invalid_value");

export type ImportChangeKind = ("added" | "changed" | "removed");

export type ImportChanges = {
  backup?: boolean;
  camera_order: boolean;
  cameras: Array<ImportItemChange>;
  defaults: Array<ImportPart>;
  detection: Array<ImportPart>;
  kept: Array<ImportSection>;
  locations: Array<ImportItemChange>;
  logins: Array<ImportItemChange>;
  masks: Array<ImportItemChange>;
  presets: Array<ImportItemChange>;
  viewing: boolean;
  zones: Array<ImportItemChange>;
};

export type ImportItemChange = {
  camera_id?: (Id | null);
  change: ImportChangeKind;
  id: Id;
  name: string;
  parts: Array<ImportPart>;
};

export type ImportItemKind = ("camera" | "preset" | "location" | "login" | "zone" | "mask");

export type ImportPart = ("name" | "state" | "connection" | "login" | "preset" | "recording" | "retention" | "video" | "text_overlays" | "detection" | "zones" | "masks" | "directory" | "purpose" | "reserve" | "username" | "polygon" | "classes" | "left_objects" | "applies_to" | "model" | "compute" | "defaults" | "stills_space" | "search");

export type ImportPassword = {
  camera_ids: Array<Id>;
  credential_id: Id;
  name: string;
  new: boolean;
  username: string;
};

export type ImportPreview = {
  blockers: Array<ImportBlocker>;
  changes: ImportChanges;
  configuration_version: Version;
  passwords: Array<ImportPassword>;
  retention?: (RetentionEstimate | null);
  schema_version: number;
  warnings: Array<ImportWarning>;
};

export type ImportSection = ("viewing" | "camera_order" | "detection" | "notifications" | "people");

export type ImportWarning = {
  code: ImportWarningCode;
  field: string;
  message: string;
};

export type ImportWarningCode = ("ignored_field" | "checked_when_imported");

export type Incident = {
  activity_end_us: TimeUs;
  activity_start_us: TimeUs;
  camera_id: Id;
  camera_kind?: string | null;
  classes: Array<number>;
  detector_ran?: boolean | null;
  end_us?: (TimeUs | null);
  found_later?: (FoundLater | null);
  kind: string;
  motion_peak?: number | null;
  region?: (Region | null);
  related?: Array<Id>;
  snapshot?: (SnapshotRef | null);
  start_us: TimeUs;
  topic?: string | null;
  track_ids: Array<Id>;
  with_person?: boolean | null;
  zone_ids: Array<Id>;
};

export type IncidentItem = {
  activity_end_us: TimeUs;
  activity_start_us: TimeUs;
  area_us?: (TimeUs | null);
  camera_id: Id;
  camera_kind?: string | null;
  classes: Array<number>;
  detector_ran?: boolean | null;
  end_us?: (TimeUs | null);
  found_later?: (FoundLater | null);
  id: Id;
  kind: string;
  motion_peak?: number | null;
  region?: (Region | null);
  related?: Array<Id>;
  snapshot?: (SnapshotRef | null);
  start_us: TimeUs;
  topic?: string | null;
  track_ids: Array<Id>;
  with_person?: boolean | null;
  zone_ids: Array<Id>;
};

export type IncidentOrder = ("desc" | "asc");

export type IncidentPage = {
  items: Array<IncidentItem>;
  next_cursor?: string | null;
};

export type IncidentSearchPage = {
  items: Array<IncidentItem>;
  next_cursor?: string | null;
  searched_from_us?: (TimeUs | null);
  total: Uint;
};

export type IncidentSearchQuery = {
  area?: string | null;
  cameras?: string | null;
  classes?: string | null;
  cursor?: string | null;
  end_us?: (TimeUs | null);
  kinds?: string | null;
  limit?: number | null;
  q?: string | null;
  similar_to?: (Id | null);
  start_us?: (TimeUs | null);
  zones?: string | null;
};

export type IncidentsQuery = {
  area?: string | null;
  cameras?: string | null;
  classes?: string | null;
  cursor?: string | null;
  end_us?: (TimeUs | null);
  kinds?: string | null;
  limit?: number | null;
  order?: (IncidentOrder | null);
  start_us?: (TimeUs | null);
  zones?: string | null;
};

export type Info = {
  build: string;
  capabilities: Array<string>;
  classes: Array<TrackClass>;
  demo?: boolean;
  id: Id;
  limits: ServerLimits;
  name?: string;
  next_spki_sha256?: Array<SpkiSha256>;
  now_us: TimeUs;
  timezone: string;
  versions: Array<string>;
};

export type InstalledModel = {
  family: string;
  input: Uint;
  licence: string;
  model?: string | null;
  name: string;
  package_sha256: string;
  version: string;
};

export type Invitation = {
  address?: string;
  expires_us: TimeUs;
  payload: PairingPayload;
};

export type IssueKey = {
  expires_us?: (TimeUs | null);
  grants: Array<PutGrant>;
  name: string;
  user_id: Id;
};

export type IssuePairing = {
  user_id: Id;
};

export type IssuedToken = {
  item: Item_for_PrincipalToken;
  token?: string | null;
};

export type Item_for_AnalysisSettings = {
  id: Id;
  value: AnalysisSettings;
  version: Version;
};

export type Item_for_BackupPlace = {
  id: Id;
  value: BackupPlace;
  version: Version;
};

export type Item_for_BackupSettings = {
  id: Id;
  value: BackupSettings;
  version: Version;
};

export type Item_for_Camera = {
  id: Id;
  value: Camera;
  version: Version;
};

export type Item_for_CameraAnalysis = {
  id: Id;
  value: CameraAnalysis;
  version: Version;
};

export type Item_for_CameraOrder = {
  id: Id;
  value: CameraOrder;
  version: Version;
};

export type Item_for_Catalog = {
  id: Id;
  value: Catalog;
  version: Version;
};

export type Item_for_Credential = {
  id: Id;
  value: Credential;
  version: Version;
};

export type Item_for_Discovery = {
  id: Id;
  value: Discovery;
  version: Version;
};

export type Item_for_Health = {
  id: Id;
  value: Health;
  version: Version;
};

export type Item_for_Mask = {
  id: Id;
  value: Mask;
  version: Version;
};

export type Item_for_ModeState = {
  id: Id;
  value: ModeState;
  version: Version;
};

export type Item_for_NotificationChannel = {
  id: Id;
  value: NotificationChannel;
  version: Version;
};

export type Item_for_NotificationRule = {
  id: Id;
  value: NotificationRule;
  version: Version;
};

export type Item_for_PrincipalToken = {
  id: Id;
  value: PrincipalToken;
  version: Version;
};

export type Item_for_Profiles_for_Array_of_ReadSetting = {
  id: Id;
  value: Profiles_for_Array_of_ReadSetting;
  version: Version;
};

export type Item_for_Storage = {
  id: Id;
  value: Storage;
  version: Version;
};

export type Item_for_Template = {
  id: Id;
  value: Template;
  version: Version;
};

export type Item_for_User = {
  id: Id;
  value: User;
  version: Version;
};

export type Item_for_VideoPlan = {
  id: Id;
  value: VideoPlan;
  version: Version;
};

export type Item_for_Viewing = {
  id: Id;
  value: Viewing;
  version: Version;
};

export type Item_for_Zone = {
  id: Id;
  value: Zone;
  version: Version;
};

export type JobState = ("pending" | "running" | "complete" | "failed");

export type KeptName = {
  name: string;
  until_us: TimeUs;
};

export type Lane = {
  allow_reorder?: boolean;
  camera_id: Id;
  codecs: Array<Codec>;
  full_quality?: boolean;
  lane: number;
  sound?: boolean;
  source: Source;
  still?: boolean;
  stream: Profile;
  tentative?: boolean;
  tracks: boolean;
};

export type LastRemoteAccessTest = {
  at_us: TimeUs;
  result: RemoteAccessTestResult;
};

export type LocationCount = {
  at_least: boolean;
  bytes: Uint;
  first_us?: (TimeUs | null);
  last_us?: (TimeUs | null);
  location_id: Id;
  name: string;
  quarantined: Uint;
  reason?: string | null;
  recorded_us: Uint;
};

export type MailgunRegion = ("us" | "eu");

export type Management = {
  driver: string;
  url: string;
};

export type Mask = {
  applies_to: MaskAppliesTo;
  camera_id: Id;
  name: string;
  polygon: Array<Point>;
};

export type MaskAppliesTo = ("motion" | "motion_and_detection");

export type MediaCommand = ({
  lanes: Array<Lane>;
  request: Uint;
  type: "subscribe";
} | {
  client_us: TimeUs;
  id: Uint;
  type: "clock";
} | {
  action: Playback;
  lane: number;
  request: Uint;
  type: "playback";
});

export type MediaConnection = {
  connection?: number | null;
  instance: Id;
  purpose: MediaPurpose;
};

export type MediaPurpose = ("live" | "archive");

export type MediaReply = ({
  client_us: TimeUs;
  id: Uint;
  server_rx_us: TimeUs;
  server_tx_us: TimeUs;
  type: "clock";
} | {
  lane: number;
  precision: PositionPrecision;
  preroll_pictures: Uint;
  request: Uint;
  sequence: Uint;
  target_us: TimeUs;
  type: "positioned";
} | {
  end_us: TimeUs;
  lane: number;
  request: Uint;
  start_us: TimeUs;
  type: "gap";
} | {
  request: Uint;
  type: "accepted";
} | {
  error: ApiError;
  request: Uint;
  type: "rejected";
} | {
  lane: number;
  reason: string;
  type: "closed";
});

export type Mode = ("continuous" | "incidents" | "off");

export type ModeRules = {
  away: number;
  home: number;
  total: number;
};

export type ModeState = {
  at_us?: (TimeUs | null);
  by?: (SwitchedBy | null);
  by_device?: string | null;
  by_name?: string | null;
  can_switch: boolean;
  from_us?: (TimeUs | null);
  mode: HouseMode;
  rules: ModeRules;
};

export type ModeSwitch = {
  at_us: TimeUs;
  by: SwitchedBy;
  by_device?: string | null;
  by_name: string;
  from_us: TimeUs;
  mode: HouseMode;
};

export type MovementPage = {
  items: Array<MovementStretch>;
  next_cursor?: string | null;
  recorded_from_us?: (TimeUs | null);
};

export type MovementQuery = {
  area: string;
  camera: Id;
  cursor?: string | null;
  end_us?: (TimeUs | null);
  limit?: number | null;
  start_us?: (TimeUs | null);
};

export type MovementStretch = {
  end_us: TimeUs;
  in_event: boolean;
  start_us: TimeUs;
};

export type MqttSettings = {
  host: string;
  keep_picture?: boolean;
  password?: string | null;
  picture_topic?: string | null;
  port: number;
  tls: boolean;
  topic: string;
  username?: string | null;
};

export type MqttView = {
  host: string;
  keep_picture: boolean;
  password_set: boolean;
  picture_topic?: string | null;
  port: number;
  tls: boolean;
  topic: string;
  username?: string | null;
};

export type NameHealth = ("setting_up" | "working" | "renewing_certificate" | "name_service_unreachable" | "retrying_registration" | "retrying_certificate" | "certificate_expired");

export type NamedConnection = {
  host: string;
  port: number;
  spki_sha256: SpkiSha256;
};

export type NewClipLink = {
  camera_id: Id;
  days: number;
  end_us: TimeUs;
  sound?: boolean;
  start_us: TimeUs;
};

export type NewRerun = {
  camera_ids: Array<Id>;
  end_us: TimeUs;
  start_us: TimeUs;
};

export type NewTrial = {
  change: TrialChange;
  day: string;
  video?: boolean;
};

export type NotMoving = ("faint" | "shown" | "hidden");

export type NotMovingLabels = ("off" | "on");

export type NotificationChannel = {
  email?: (EmailView | null);
  header_names: Array<string>;
  mqtt?: (MqttView | null);
  name: string;
  signing_secret_set: boolean;
  token_set: boolean;
  type: ChannelType;
};

export type NotificationDeliveries = {
  items: Array<NotificationDelivery>;
};

export type NotificationDelivery = {
  attempts: number;
  channel_id: Id;
  created_us: TimeUs;
  error?: string | null;
  finished_us?: (TimeUs | null);
  incident_id: Id;
  next_attempt_us?: (TimeUs | null);
  phase: string;
  picture: string;
  rule_id: Id;
  sequence: Uint;
  state: DeliveryState;
  status?: number | null;
};

export type NotificationRule = {
  apple_devices?: (AppleDevices | null);
  cameras?: Array<Id>;
  channel_ids: Array<Id>;
  classes?: Array<number>;
  cooldown_us: Uint;
  enabled: boolean;
  kinds?: Array<string>;
  left_objects?: boolean;
  modes?: Array<HouseMode> | null;
  name: string;
  schedule?: (NotificationSchedule | null);
  send_end?: boolean;
  zones?: Array<Id>;
};

export type NotificationSchedule = {
  intervals: Array<WeeklyInterval>;
  zone: string;
};

export type Origin = ("server" | "template" | "camera");

export type OsdRect = {
  height: number;
  kind: string;
  width: number;
  x: number;
  y: number;
};

export type OutsideAccess = {
  cleanup_warning?: string | null;
  enabled: boolean;
  external_port: number;
  forward_to?: string | null;
  last_test?: (LastRemoteAccessTest | null);
  mapped_port?: number | null;
  mapping: OutsideMapping;
  public_address?: string | null;
  url?: string | null;
};

export type OutsideMapping = ("disabled" | "pending" | "nat_pmp" | "upnp" | "manual");

export type OwnLeaf = {
  key: string;
  stream: Profile;
};

export type OwnName = {
  change_from_us?: TimeUs;
  correct_until_us?: TimeUs;
  kept: Array<KeptName>;
  kept_until_us?: TimeUs;
  name?: string;
  offered: boolean;
  state?: OwnNameState;
  stops_us?: TimeUs;
  unreachable: boolean;
  url?: string;
  version: Version;
};

export type OwnNameCheck = {
  name: string;
  reason?: OwnNameReason;
  result: OwnNameResult;
};

export type OwnNameReason = ("too_short" | "too_long" | "characters" | "start" | "end" | "hyphens" | "automatic" | "ours" | "brand" | "offensive" | "other");

export type OwnNameResult = ("free" | "yours" | "kept" | "taken" | "not_allowed");

export type OwnNameState = ("dns" | "dns_failed" | "certificate" | "certificate_failed" | "certificate_limit" | "ready" | "stopped");

export type OwnSave = ({
  result: "saved";
  version: Version;
} | {
  result: "address_changed";
} | {
  leaves: Array<OwnLeaf>;
  result: "changed_since";
} | {
  result: "superseded";
} | {
  code: string;
  field?: string | null;
  message?: string | null;
  reason?: string | null;
  result: "not_saved";
});

export type PageQuery = {
  cursor?: string | null;
  limit?: number | null;
};

export type Page_for_Item_for_BackupPlace = {
  items: Array<Item_for_BackupPlace>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Camera = {
  items: Array<Item_for_Camera>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Catalog = {
  items: Array<Item_for_Catalog>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Credential = {
  items: Array<Item_for_Credential>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Mask = {
  items: Array<Item_for_Mask>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_NotificationChannel = {
  items: Array<Item_for_NotificationChannel>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_NotificationRule = {
  items: Array<Item_for_NotificationRule>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_PrincipalToken = {
  items: Array<Item_for_PrincipalToken>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Storage = {
  items: Array<Item_for_Storage>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Template = {
  items: Array<Item_for_Template>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_User = {
  items: Array<Item_for_User>;
  next_cursor?: string | null;
};

export type Page_for_Item_for_Zone = {
  items: Array<Item_for_Zone>;
  next_cursor?: string | null;
};

export type Page_for_ModeSwitch = {
  items: Array<ModeSwitch>;
  next_cursor?: string | null;
};

export type Page_for_Range = {
  items: Array<Range>;
  next_cursor?: string | null;
};

export type Page_for_Talk = {
  items: Array<Talk>;
  next_cursor?: string | null;
};

export type Page_for_TimedStill = {
  items: Array<TimedStill>;
  next_cursor?: string | null;
};

export type PairingPayload = {
  code: string;
  installation_id: Id;
  origin: string;
  spki_sha256: SpkiSha256;
};

export type PasswordSignIn = {
  delivery: Delivery;
  email: string;
  name: string;
  password: string;
};

export type PeerAccess = {
  devices: Array<PeerDevice>;
  enabled: boolean;
  offered: boolean;
  problem?: PeerProblem;
  state: PeerState;
  version: Version;
};

export type PeerConnection = {
  app?: (PeerKey | null);
  notifications?: (PeerKey | null);
  relays: Array<PeerRelay>;
  server_key: string;
};

export type PeerDevice = {
  id: Id;
  name: string;
  set_up: boolean;
};

export type PeerKey = {
  key: string;
  pass?: string | null;
  pass_expires_us?: (TimeUs | null);
};

export type PeerProblem = ("relay" | "name_service" | "pass" | "another_server" | "needs_plus");

export type PeerRelay = {
  discovery_port: number;
  url: string;
};

export type PeerState = ("off" | "starting" | "ready" | "unreachable");

export type PeerTest = {
  result: PeerTestResult;
};

export type PeerTestResult = ("ok" | "name_service" | "relay" | "no_answer");

export type PictureCount = {
  bytes?: (Uint | null);
};

export type PictureQuery = {
  at_us: TimeUs;
  tolerance_us?: (Uint | null);
  width?: (Uint | null);
};

export type Pictures = {
  times_us: Array<TimeUs>;
};

export type PicturesQuery = {
  end_us: TimeUs;
  limit?: number | null;
  start_us: TimeUs;
};

export type PlainMotion = ("faint" | "listed" | "hidden");

export type PlainMotionTiles = ("off" | "on");

export type PlanState = ("ready" | "unsupported" | "stale" | "applying" | "verified" | "failed" | "restored" | "rollback_failed");

export type PlanVideo = {
  scope?: VideoPlanScope;
  settings: Array<ReadSetting>;
  stream: Profile;
  targets: Array<Target>;
};

export type Playback = ({
  at_us: TimeUs;
  exact_start?: boolean;
  op: "play";
  rate_quarters: number;
  sequence?: (Uint | null);
} | {
  op: "pause";
} | {
  at_us: TimeUs;
  op: "seek";
} | {
  at_us: TimeUs;
  op: "scrub";
} | {
  direction: Direction;
  from_us: TimeUs;
  op: "step";
  sequence: Uint;
} | {
  for_request: Uint;
  op: "credit";
  pictures: number;
});

export type PlusAccess = {
  active: boolean;
  key_ending?: string;
  offered: boolean;
  problem?: PlusProblem;
  required: boolean;
  server?: string;
  status?: PlusStatus;
  until_us?: TimeUs;
  version: Version;
  works_until_us?: TimeUs;
};

export type PlusProblem = ("another_server" | "unknown_key" | "unreachable");

export type PlusStatus = ("active" | "expired" | "suspended" | "revoked");

export type Point = {
  x: number;
  y: number;
};

export type PositionPrecision = ("exact" | "nearest_key" | "gap_edge" | "decode_limit");

export type PrincipalKind = ("device" | "key");

export type PrincipalToken = {
  created_us: TimeUs;
  expires_us?: (TimeUs | null);
  grants?: Array<Grant> | null;
  name: string;
  parent_id?: (Id | null);
  user_id: Id;
};

export type Probe = {
  bitrate_bps?: (Uint | null);
  codec?: string | null;
  fps?: number | null;
  height?: number | null;
  largest_key_bytes?: (Uint | null);
  longest_key_interval_us?: (Uint | null);
  median_key_interval_us?: (Uint | null);
  width?: number | null;
};

export type Profile = ("main" | "sub");

export type Profiles_for_Array_of_EffectiveSetting = {
  main: Array<EffectiveSetting>;
  sub: Array<EffectiveSetting>;
};

export type Profiles_for_Array_of_ReadSetting = {
  main: Array<ReadSetting>;
  sub: Array<ReadSetting>;
};

export type Profiles_for_Nullable_String = {
  main?: string | null;
  sub?: string | null;
};

export type Profiles_for_StreamHealth = {
  main: StreamHealth;
  sub: StreamHealth;
};

export type PutAnalysisSettings = {
  defaults: CameraAnalysisValues;
  detector: DetectorSetting;
  preview_max_bytes?: Uint;
  search?: SearchSetting;
  timed_stills_max_bytes?: Uint;
};

export type PutBackup = {
  analysis?: (PutAnalysisSettings | null);
  backup?: (BackupSettings | null);
  backup_places?: Record<string, BackupPlace> | null;
  camera_analysis?: Record<string, PutCameraAnalysis>;
  camera_events?: (PutCameraEventsConfig | null);
  camera_order?: Array<Id> | null;
  cameras: Record<string, PutCamera>;
  credentials: Record<string, BackupCredential>;
  defaults: PutProfiles_for_Array_of_Setting;
  masks?: Record<string, PutMask>;
  schema_version: 0 | 1 | 2;
  storage: Record<string, PutStorage>;
  templates: Record<string, PutTemplate>;
  viewing?: (PutViewing | null);
  zones?: Record<string, PutZone>;
};

export type PutBackupPlace = {
  enabled: boolean;
  kind: string;
  name: string;
  secret_access_key?: string | null;
  settings: BackupPlaceSettings;
};

export type PutCamera = ({
  camera_events?: (CameraEventsMode | null);
  credential_id?: (Id | null);
  enabled?: boolean;
  endpoints: PutProfiles_for_Nullable_String;
  management?: (PutManagement | null);
  name: string;
  settings: PutProfiles_for_Array_of_Setting;
  sound?: (SoundMode | null);
  speaker?: (SpeakerMode | null);
  state: CameraState;
  template_id?: (Id | null);
  text_overlays?: Array<TextOverlay> | null;
  text_overlays_follow_defaults?: boolean | null;
  text_overlays_viewing_version?: (Version | null);
} | {
  camera_events?: (CameraEventsMode | null);
  credential_id?: (Id | null);
  enabled: boolean;
  endpoints: PutProfiles_for_Nullable_String;
  management?: (PutManagement | null);
  name: string;
  settings: PutProfiles_for_Array_of_Setting;
  sound?: (SoundMode | null);
  speaker?: (SpeakerMode | null);
  state?: CameraState;
  template_id?: (Id | null);
  text_overlays?: Array<TextOverlay> | null;
  text_overlays_follow_defaults?: boolean | null;
  text_overlays_viewing_version?: (Version | null);
});

export type PutCameraAnalysis = Record<string, unknown>;

export type PutCameraEventTopicMapping = (string | PutCameraEventTopicRule);

export type PutCameraEventTopicRule = {
  item?: string | null;
  kind: string;
};

export type PutCameraEventsConfig = {
  topics?: Record<string, PutCameraEventTopicMapping>;
};

export type PutCameraOrder = {
  camera_ids: Array<Id>;
};

export type PutCameraState = {
  state: CameraState;
};

export type PutCredential = {
  name: string;
  password?: string | null;
  username: string;
};

export type PutDownWatch = {
  addresses?: Array<string>;
  again?: string;
  enabled: boolean;
};

export type PutGrant = {
  camera_id: Id;
  live: boolean;
  playback: boolean;
  sound?: boolean;
  talk?: boolean;
};

export type PutManagement = {
  driver: string;
  url: string;
};

export type PutMask = {
  applies_to: MaskAppliesTo;
  camera_id: Id;
  name: string;
  polygon: Array<Point>;
};

export type PutMode = {
  mode: HouseMode;
  now?: boolean;
};

export type PutNotificationChannel = {
  name: string;
  settings?: (ChannelSettings | null);
  type: ChannelType;
};

export type PutOwnName = {
  name: string;
};

export type PutPeerAccess = {
  enabled: boolean;
};

export type PutPeerKeys = {
  app: string;
  notifications?: string | null;
};

export type PutPlanVideo = {
  scope?: VideoPlanScope;
  settings: Array<Setting>;
  stream: Profile;
  targets: Array<PutTarget>;
};

export type PutPlus = {
  key?: string;
  move?: boolean;
};

export type PutProfiles_for_Array_of_Setting = {
  main: Array<Setting>;
  sub: Array<Setting>;
};

export type PutProfiles_for_Nullable_String = {
  main?: string | null;
  sub?: string | null;
};

export type PutRange = {
  end_us: TimeUs;
  start_us: TimeUs;
};

export type PutRemoteAccess = {
  enabled?: boolean | null;
  external_port?: number | null;
  outside_enabled?: boolean | null;
};

export type PutStorage = {
  directory: string;
  name: string;
  purpose: StoragePurpose;
  reserve_bytes: Uint;
};

export type PutTarget = {
  camera_id: Id;
  version: Version;
};

export type PutTemplate = {
  name: string;
  settings: PutProfiles_for_Array_of_Setting;
};

export type PutUser = {
  can_switch_mode?: boolean | null;
  email?: string | null;
  grants: Array<PutGrant>;
  may_send_links?: boolean | null;
  name: string;
  role: Role;
};

export type PutViewing = {
  date_pattern?: string | null;
  default_text_overlays?: Array<TextOverlay> | null;
  labels: BoxLabels;
  not_moving: NotMoving;
  not_moving_labels?: (NotMovingLabels | null);
  plain_motion: PlainMotion;
  plain_motion_tiles?: (PlainMotionTiles | null);
  text_overlay_style?: (TextOverlayStyle | null);
  tile_boxes: TileBoxes;
  time_format?: (TimeFormat | null);
  time_pattern?: string | null;
};

export type PutZone = {
  camera_id: Id;
  classes?: Array<number>;
  left_objects?: boolean;
  name: string;
  polygon: Array<Point>;
};

export type Range = {
  end_us: TimeUs;
  start_us: TimeUs;
};

export type RangeQuery = {
  end_us: TimeUs;
  start_us: TimeUs;
  stream: Profile;
};

export type ReadSetting = {
  key: string;
  value?: unknown;
};

export type RebindRemoteName = {
  code: string;
  name: string;
};

export type ReboundRemoteAccess = {
  code: string;
  status: RemoteAccess;
};

export type RecorderAction = ("start" | "stop" | "restart");

export type RecorderCommand = {
  action: RecorderAction;
};

export type Recovery = {
  checked: Uint;
  state: string;
  total?: (Uint | null);
};

export type Redeem = {
  code: string;
  delivery: Delivery;
  name: string;
};

export type RedeemLocalTicket = {
  name: string;
  ticket: string;
};

export type Region = {
  height: number;
  width: number;
  x: number;
  y: number;
};

export type RegisterApplePush = {
  key_id: Id;
  public_key: string;
  token: string;
  topic: string;
};

export type RemoteAccess = {
  can_rebind?: boolean;
  certificate: RemoteCertificate;
  cleanup_pending: boolean;
  enabled: boolean;
  expires_us?: (TimeUs | null);
  lan_addresses_reported?: boolean | null;
  name_health?: (NameHealth | null);
  outside?: (OutsideAccess | null);
  recovery_code_pending?: boolean;
  unavailable_reason?: string | null;
  url?: string | null;
  version: Version;
};

export type RemoteAccessEcho = {
  proof: string;
};

export type RemoteAccessTest = {
  detail: string;
  result: RemoteAccessTestResult;
};

export type RemoteAccessTestResult = ("ok" | "refused" | "timed_out" | "certificate" | "other_server");

export type RemoteCertificate = ("disabled" | "pending" | "ready" | "renewal_failed" | "expired" | "failed");

export type RemoteRecoveryCode = {
  code: string;
};

export type Removal = {
  footage: RemovalFootage;
  name: string;
  pictures: string;
  started_us: TimeUs;
};

export type RemovalCount = {
  events: EventCount;
  footage: FootageCount;
  pictures: PictureCount;
  rules: RuleChanges;
};

export type RemovalFootage = {
  at_least: boolean;
  bytes_left: Uint;
  locations: Array<RemovalLocation>;
  quarantined: Uint;
  segments_left: Uint;
};

export type RemovalLocation = {
  bytes_left: Uint;
  location_id: Id;
  name: string;
  segments_left: Uint;
  state: string;
};

export type Removed = {
  camera_id: Id;
  removal: Removal;
  version: Version;
};

export type RequestRemoteRecoveryCode = {
  replace: boolean;
};

export type Rerun = {
  added: Uint;
  camera_ids: Array<Id>;
  done_us: Uint;
  end_us: TimeUs;
  ended_us?: (TimeUs | null);
  id: Id;
  left_s?: (Uint | null);
  made_us: TimeUs;
  model?: string | null;
  reason?: string | null;
  start_us: TimeUs;
  state: RerunState;
  total_us: Uint;
  unread_days: Uint;
};

export type RerunDay = {
  day: string;
  end_us: TimeUs;
  start_us: TimeUs;
  takes_s: Uint;
  video_us: Uint;
};

export type RerunOffer = {
  model: string;
  since_us: TimeUs;
};

export type RerunState = ("queued" | "running" | "waiting" | "paused" | "finished" | "stopped" | "failed" | "taking_away");

export type RerunVideo = {
  days: Array<RerunDay>;
};

export type RerunVideoQuery = {
  camera_id?: (Id | null);
};

export type Reruns = {
  items: Array<Rerun>;
  offer?: (RerunOffer | null);
};

export type Resource = ({
  data: Catalog;
  kind: "catalog";
} | {
  data: Camera;
  kind: "camera";
} | {
  data: Health;
  kind: "health";
} | {
  data: Footage;
  kind: "footage";
} | {
  data: Profiles_for_Array_of_ReadSetting;
  kind: "defaults";
} | {
  data: Template;
  kind: "template";
} | {
  data: Storage;
  kind: "storage";
} | {
  data: Credential;
  kind: "credential";
} | {
  data: User;
  kind: "user";
} | {
  data: PrincipalToken;
  kind: "device";
} | {
  data: PrincipalToken;
  kind: "key";
} | {
  data: Zone;
  kind: "zone";
} | {
  data: Mask;
  kind: "mask";
} | {
  data: AnalysisSettings;
  kind: "analysis";
} | {
  data: CameraAnalysis;
  kind: "camera_analysis";
} | {
  data: Incident;
  kind: "incident";
} | {
  data: Track;
  kind: "track";
} | {
  data: NotificationRule;
  kind: "notification_rule";
} | {
  data: NotificationChannel;
  kind: "notification_channel";
} | {
  data: Removal;
  kind: "removal";
} | {
  data: Viewing;
  kind: "viewing";
} | {
  data: CameraOrder;
  kind: "camera_order";
} | {
  data: BackupSettings;
  kind: "backup";
} | {
  data: BackupPlace;
  kind: "backup_place";
} | {
  data: ModeState;
  kind: "mode";
} | {
  data: Talking;
  kind: "talking";
} | {
  data?: unknown;
  kind: string;
});

export type Resume = {
  after: Uint;
  generation: Id;
};

export type RetainedFootage = {
  camera_id: Id;
  main_bytes: Uint;
  partial: boolean;
  sub_bytes: Uint;
};

export type RetentionCamera = {
  camera_id: Id;
  events?: (Uint | null);
  streams: Array<RetentionStream>;
};

export type RetentionChange = ({
  kind: "defaults";
  value: PutProfiles_for_Array_of_Setting;
  version?: (Version | null);
} | {
  id: Id;
  kind: "preset";
  value: PutTemplate;
  version: Version;
} | {
  id: Id;
  kind: "camera";
  value: PutCamera;
  version: Version;
} | {
  kind: "copy";
  value: CopySettings;
});

export type RetentionEstimate = {
  at_us: TimeUs;
  cameras: Array<RetentionCamera>;
  incomplete: Array<RetentionLocation>;
};

export type RetentionGap = ("away" | "checking");

export type RetentionLocation = {
  location_id: Id;
  name: string;
  reason: RetentionGap;
};

export type RetentionPreview = {
  estimate: RetentionEstimate;
  expires_us: TimeUs;
  id: Id;
};

export type RetentionStream = {
  bytes: Uint;
  first_us?: (TimeUs | null);
  last_us?: (TimeUs | null);
  recorded_us: Uint;
  stream: Profile;
};

export type Role = ("admin" | "viewer");

export type RtspApproval = {
  candidate_id: Id;
  port: number;
};

export type RuleChanges = {
  changed: Array<RuleName>;
  turned_off: Array<RuleName>;
};

export type RuleName = {
  id: Id;
  name: string;
};

export type SaveOwnVideo = {
  camera_id: Id;
};

export type SearchSetting = {
  enabled: boolean;
};

export type SearchStatus = {
  downloaded_percent?: number | null;
  model?: string | null;
  searched_from_us?: (TimeUs | null);
  state: string;
  waiting: Uint;
};

export type Section = ("recording" | "retention" | "video" | "camera_events");

export type ServerLimits = {
  coverage_max_buckets?: number | null;
  coverage_max_cameras?: number | null;
  export_max_bytes: Uint;
  export_max_duration_us: Uint;
  export_max_gaps?: number | null;
  media_instances_per_credential?: number | null;
  playback_credit_max: number;
  playback_max_duration_us: Uint;
};

export type ServerSettings = {
  account_email_channel_id?: (Id | null);
  certificate_sha256?: string | null;
  data_directory: string;
  listen: string;
  origin: string;
  quota_bytes?: (Uint | null);
  quota_location_id?: (Id | null);
  segment_us: Uint;
  time_format?: TimeFormat;
};

export type Session = {
  grants: Array<Grant>;
  kind: PrincipalKind;
  may_send_links?: boolean;
  principal_id: Id;
  role: Role;
  user_id: Id;
};

export type SetPassword = {
  password: string;
};

export type Setting = ({
  key: "mode";
  value: Mode;
} | {
  key: "pre_roll_us";
  value: Uint;
} | {
  key: "post_roll_us";
  value: Uint;
} | {
  key: "max_age_us";
  value: Uint;
} | {
  key: "max_bytes";
  value: Uint;
} | {
  key: "location_id";
  value: (Id | null);
} | {
  key: "timed_stills";
  value: TimedStills;
} | {
  key: "codec";
  value: (Codec | null);
} | {
  key: "width";
  value: number | null;
} | {
  key: "height";
  value: number | null;
} | {
  key: "fps";
  value: number | null;
} | {
  key: "bitrate_bps";
  value: (Uint | null);
} | {
  key: "bitrate_mode";
  value: (BitrateMode | null);
} | {
  key: "quality";
  value: number | null;
} | {
  key: "key_interval_frames";
  value: number | null;
} | {
  key: "smart_codec";
  value: boolean | null;
} | {
  key: "osd_clock";
  value: boolean | null;
} | {
  key: "osd_title";
  value: boolean | null;
} | {
  key: "time_server";
  value: string | null;
});

export type SignInChallenge = {
  challenge: Id;
};

export type Size = {
  height: number;
  width: number;
};

export type SlowedDetection = {
  managed_per_s: number;
  since_us: TimeUs;
  wanted_per_s: number;
};

export type SmtpSecurity = ("tls" | "start_tls");

export type Snapshot = {
  generation: Id;
  items: Array<Entry>;
  next_cursor?: string | null;
  revision: Uint;
};

export type SnapshotCrop = ("subject");

export type SnapshotImageQuery = {
  crop?: (SnapshotCrop | null);
  width?: (Uint | null);
};

export type SnapshotRef = {
  at_us: TimeUs;
  id: Id;
  subject?: (SubjectCrop | null);
  widths: Array<Uint>;
};

export type SoundCoverage = {
  ranges: Array<SoundRange>;
  truncated: boolean;
};

export type SoundCoverageQuery = {
  end_us: TimeUs;
  start_us: TimeUs;
  stream: Profile;
};

export type SoundLevels = {
  microphone?: number | null;
  noise_reduction?: number | null;
  speaker?: number | null;
};

export type SoundMode = ("off" | "live" | "recorded");

export type SoundRange = {
  end_us: TimeUs;
  start_us: TimeUs;
};

export type Source = ({
  kind: "live";
} | {
  analysis_run_id?: (Id | null);
  follow?: boolean;
  kind: "recorded";
  range: PutRange;
});

export type Space = {
  estimated_days?: number | null;
  fault?: (StorageFault | null);
  footage_bytes?: (Uint | null);
  footage_partial?: boolean;
  free_bytes?: (Uint | null);
  id: Id;
  images_bytes?: (Uint | null);
  mounted: boolean;
  used_bytes?: (Uint | null);
  volume_id?: string | null;
  write_bytes_per_second?: number | null;
  written_24h_bytes?: (Uint | null);
};

export type SpeakerHealth = {
  offered?: Array<string>;
  reason?: string | null;
  state: string;
  turned_off?: string | null;
};

export type SpeakerMode = ("off" | "on");

export type SpkiSha256 = string;

export type StartVisit = {
  delivery: Delivery;
};

export type Status = {
  at_us: TimeUs;
  backup?: (BackupStatus | null);
  cameras: Array<Item_for_Health>;
  components: Record<string, string>;
  cpu_percent: number;
  data_images?: (DataImages | null);
  index_bytes: Uint;
  last_incident_us?: (TimeUs | null);
  memory_bytes: Uint;
  recovery: Recovery;
  retained?: Array<RetainedFootage>;
  search?: (SearchStatus | null);
  storage: Array<Space>;
  timed_stills?: Array<TimedStillsStatus>;
  uptime_us: Uint;
};

export type Storage = {
  directory: string;
  name: string;
  purpose: StoragePurpose;
  reserve_bytes: Uint;
};

export type StorageFault = {
  code: string;
  since_us: TimeUs;
};

export type StoragePurpose = ("footage" | "index" | "images");

export type StreamCoverage = {
  camera_id: Id;
  earliest_us?: (TimeUs | null);
  runs: Array<SummaryRun>;
  stream: Profile;
};

export type StreamFootage = {
  earliest_us: TimeUs;
  last_end_us?: (TimeUs | null);
  recording_since_us?: (TimeUs | null);
  rewrites: Uint;
};

export type StreamHealth = {
  accepts_key_request?: boolean | null;
  current_video: Array<ReadSetting>;
  key_age_us?: (Uint | null);
  last_picture_us?: (TimeUs | null);
  offered_sizes?: Array<Size>;
  offline_reason?: string | null;
  osd_rects?: Array<OsdRect>;
  probe: Probe;
  reconnects: Uint;
  recording?: boolean;
  since_us: TimeUs;
  sound?: (StreamSound | null);
  state: StreamState;
  warnings: Array<string>;
};

export type StreamSound = {
  channels?: number | null;
  offered?: string | null;
  rate?: number | null;
  state: string;
};

export type StreamState = ("disabled" | "connecting" | "live" | "stalled" | "refused" | "auth_failed" | "unsupported" | "offline");

export type SubjectCrop = {
  region: Region;
  widths: Array<Uint>;
};

export type Subscriptions = {
  lanes: Array<Lane>;
  request: Uint;
};

export type SummaryRun = {
  end_us: TimeUs;
  recorded_us: Uint;
  start_us: TimeUs;
};

export type SwitchedBy = ("person" | "key" | "phones" | "other");

export type Talk = {
  at_us: TimeUs;
  by_device?: string | null;
  by_name: string;
  duration_us?: (Uint | null);
};

export type TalkCommand = ({
  talk: number;
  type: "start";
} | {
  talk: number;
  type: "stop";
});

export type TalkReply = ({
  block_samples: number;
  longest_us: Uint;
  rate: number;
  talk: number;
  type: "ready";
} | {
  name?: string | null;
  reason: string;
  talk: number;
  type: "refused";
} | {
  reason: string;
  talk: number;
  type: "ended";
});

export type Talking = {
  camera_id: Id;
  name: string;
  since_us: TimeUs;
};

export type Target = {
  camera_id: Id;
  version: Version;
};

export type Template = {
  name: string;
  settings: Profiles_for_Array_of_ReadSetting;
};

export type TestBackupPlace = {
  secret_access_key?: string | null;
  settings: BackupPlaceSettings;
};

export type TextAnchor = ("top_left" | "top_center" | "top_right" | "middle_left" | "middle_center" | "middle_right" | "bottom_left" | "bottom_center" | "bottom_right");

export type TextBackground = ("none" | "box");

export type TextEdge = ("shadow" | "outline" | "none");

export type TextFont = ("system" | "rounded");

export type TextOverlay = {
  anchor: TextAnchor;
  enabled: boolean;
  margin_pct: number;
  style?: (TextOverlayOverride | null);
  template: string;
};

export type TextOverlayOverride = {
  background?: (TextBackground | null);
  color?: string | null;
  edge?: (TextEdge | null);
  font?: (TextFont | null);
  opacity_pct?: number | null;
  size_pct?: number | null;
  weight?: (TextWeight | null);
};

export type TextOverlayStyle = {
  background: TextBackground;
  color: string;
  edge: TextEdge;
  font: TextFont;
  opacity_pct: number;
  size_pct: number;
  weight: TextWeight;
};

export type TextWeight = ("regular" | "bold");

export type TileBoxes = ("from_320" | "never");

export type TimeFormat = ("24h" | "12h");

export type TimeUs = number;

export type TimedStill = {
  height: number;
  time_us: TimeUs;
  width: number;
};

export type TimedStillNearestQuery = {
  t: TimeUs;
};

export type TimedStills = {
  every_s: number;
};

export type TimedStillsQuery = {
  cursor?: string | null;
  from: TimeUs;
  limit?: number | null;
  to: TimeUs;
};

export type TimedStillsStatus = {
  bytes: Uint;
  camera_id: Id;
  count: Uint;
  newest_us?: (TimeUs | null);
  skipped: Uint;
};

export type Track = {
  analysis_run_id?: (Id | null);
  attributes?: Record<string, string>;
  camera_id: Id;
  class: number;
  confirmed_us?: (TimeUs | null);
  end_reason?: string | null;
  end_us?: (TimeUs | null);
  last_us: TimeUs;
  max_confidence: number;
  model_version?: string | null;
  moved_us?: (TimeUs | null);
  predecessor_id?: (Id | null);
  start_us: TimeUs;
  stationary_since_us?: (TimeUs | null);
  successor_id?: (Id | null);
  zone_ids?: Array<Id>;
};

export type TrackClass = {
  code: number;
  name: string;
  parent?: number | null;
};

export type TrackDetail = {
  analysis_run_id?: (Id | null);
  attributes?: Record<string, string>;
  camera_id: Id;
  class: number;
  confirmed_us?: (TimeUs | null);
  end_reason?: string | null;
  end_us?: (TimeUs | null);
  id: Id;
  last_us: TimeUs;
  max_confidence: number;
  model_version?: string | null;
  moved_us?: (TimeUs | null);
  predecessor_id?: (Id | null);
  samples?: Array<TrackSample> | null;
  start_us: TimeUs;
  stationary_since_us?: (TimeUs | null);
  successor_id?: (Id | null);
  zone_ids?: Array<Id>;
};

export type TrackQuery = {
  samples?: boolean | null;
  start_us?: (TimeUs | null);
};

export type TrackSample = [TimeUs, number, number, number, number, number];

export type Trial = {
  after: Uint;
  also?: (TrialAlso | null);
  before?: (Uint | null);
  camera_ids: Array<Id>;
  changed?: (TrialChanged | null);
  check?: (TrialCheck | null);
  counted: TrialCounts;
  day: string;
  dots: Array<TrialDot>;
  end_us: TimeUs;
  goes: Uint;
  id: Id;
  mode_unknown_until_us?: (TimeUs | null);
  new: Uint;
  oldest_day?: string | null;
  rules: Array<TrialRuleCount>;
  start_us: TimeUs;
  stays: Uint;
  stays_unsure: boolean;
  uncovered: boolean;
  unknown: Array<TrialGap>;
  unsure: Uint;
};

export type TrialAlso = {
  before: Uint;
  counted: TrialCounts;
  goes: Uint;
  new: Uint;
  unsure: Uint;
};

export type TrialChange = {
  confidence?: (TrialConfidence | null);
  mask?: (TrialMask | null);
  model?: (TrialModel | null);
  rule?: (TrialRule | null);
  zone?: (TrialZone | null);
};

export type TrialChanged = {
  at_us: TimeUs;
  made: boolean;
};

export type TrialCheck = {
  done_us: Uint;
  kept: Array<TrialSpan>;
  kept_us: Uint;
  left_s?: (Uint | null);
  looked: Array<TrialSpan>;
  no_close_up: boolean;
  no_video: Uint;
  not_found: Uint;
  state: TrialCheckState;
  total_us: Uint;
  unread_us: Uint;
  whole_day: boolean;
};

export type TrialCheckState = ("queued" | "running" | "waiting" | "paused" | "finished" | "failed" | "stopped");

export type TrialConfidence = {
  camera_id: Id;
  min_confidence?: number | null;
  strong_confidence?: number | null;
};

export type TrialCounts = ("events" | "motion" | "alerts");

export type TrialDot = {
  held?: boolean | null;
  x: number;
  y: number;
};

export type TrialEvent = {
  at_us: TimeUs;
  camera_id: Id;
  classes: Array<number>;
  end_us: TimeUs;
  incident?: (IncidentItem | null);
  picture?: (Id | null);
  verdict: TrialVerdict;
};

export type TrialEvents = {
  items: Array<TrialEvent>;
  next?: number | null;
};

export type TrialEventsQuery = {
  from?: number | null;
  limit?: number | null;
  verdict?: (TrialVerdict | null);
};

export type TrialGap = {
  camera_id: Id;
  end_us: TimeUs;
  reason: TrialGapReason;
  start_us: TimeUs;
};

export type TrialGapReason = ("detection_off" | "server_off");

export type TrialMask = {
  id?: (Id | null);
  value: PutMask;
};

export type TrialModel = {
  camera_id: Id;
  model: string;
};

export type TrialRule = {
  id?: (Id | null);
  value: NotificationRule;
};

export type TrialRuleCount = {
  after: Uint;
  before: Uint;
  id: Id;
  name: string;
};

export type TrialSpan = {
  end_us: TimeUs;
  start_us: TimeUs;
};

export type TrialVerdict = ("stays" | "goes" | "new" | "unsure");

export type TrialZone = {
  id?: (Id | null);
  value: PutZone;
};

export type TryBackupPlace = {
  new_folder?: boolean;
};

export type Uint = number;

export type User = {
  can_switch_mode?: boolean;
  email?: string | null;
  grants: Array<Grant>;
  may_send_links?: boolean;
  name: string;
  role: Role;
};

export type VerifySignIn = {
  challenge: Id;
  code: string;
};

export type Version = number;

export type VideoOutcome = {
  after_daily_bytes?: (Uint | null);
  before_daily_bytes?: (Uint | null);
  camera_id: Id;
  channels?: Array<VideoTextChannel>;
  fields?: Array<FieldPreview>;
  own_save?: (OwnSave | null);
  probe?: (Probe | null);
  state: PlanState;
  warnings: Array<string>;
};

export type VideoPlan = {
  expires_us: TimeUs;
  outcomes: Array<VideoOutcome>;
  request: PlanVideo;
  state: JobState;
};

export type VideoPlanScope = ("camera_text");

export type VideoTextChannel = {
  channel: Uint;
  fields: Array<FieldPreview>;
  state: PlanState;
  streams: Array<Profile>;
};

export type Viewing = {
  date_pattern?: string | null;
  default_text_overlays?: Array<TextOverlay> | null;
  labels: BoxLabels;
  not_moving: NotMoving;
  not_moving_labels?: NotMovingLabels;
  plain_motion: PlainMotion;
  plain_motion_tiles?: PlainMotionTiles;
  text_overlay_style?: (TextOverlayStyle | null);
  tile_boxes: TileBoxes;
  time_format?: TimeFormat;
  time_pattern?: string | null;
};

export type Weekday = ("mon" | "tue" | "wed" | "thu" | "fri" | "sat" | "sun");

export type WeeklyInterval = {
  day: Weekday;
  end_minute: number;
  start_minute: number;
};

export type Zone = {
  camera_id: Id;
  classes?: Array<number>;
  left_objects?: boolean;
  name: string;
  polygon: Array<Point>;
};
