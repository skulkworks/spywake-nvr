//! The HTTP inventory only describes operations; it installs no handlers.
use schemars::{
    JsonSchema,
    r#gen::{SchemaGenerator, SchemaSettings},
};
use serde_json::{Value, json};
use sw_api::*;

/// Analysis configuration routes (`/zones`, `/zones/{id}`, `/masks`, `/masks/{id}`, `/analysis`,
/// `/cameras/{id}/analysis`, `/cameras/{id}/analysis/effective`), turned on.
/// Turning this on means regenerating `generated/openapi.json` and `generated/api.ts`, and
/// `sw-server`'s boundary test (`boundaries::running_public_routes_match_openapi`) then demands
/// the handlers in `sw-serve`.
const ANALYSIS_CONFIGURATION_ROUTES: bool = true;

/// Analysis read routes (`/cameras/{id}/tracks`, `/tracks/{id}`, `/incidents`, `/incidents/{id}`,
/// `/activity`, `/activity/days`), turned on. Turning this on means regenerating
/// `generated/openapi.json` and `generated/api.ts`, and `sw-server`'s boundary test
/// (`boundaries::running_public_routes_match_openapi`) then demands the handlers in `sw-serve`.
const ANALYSIS_READ_ROUTES: bool = true;

/// Analysis image routes (`/snapshots/{id}`, `/cameras/{id}/picture`, `/cameras/{id}/pictures`),
/// turned on. Turning this on means regenerating `generated/openapi.json` and
/// `generated/api.ts`, and `sw-server`'s boundary test
/// (`boundaries::running_public_routes_match_openapi`) then demands the handlers in `sw-serve`.
const ANALYSIS_IMAGE_ROUTES: bool = true;

/// Camera state routes (`PUT /cameras/{id}/state`, the `state` filter of `GET /catalog` and
/// `GET /cameras`, and `GET /configuration?schema=1`), turned on. Turning this on
/// means regenerating `generated/openapi.json` and `generated/api.ts`, and `sw-server`'s boundary
/// test (`boundaries::running_public_routes_match_openapi`) then demands the handlers in `sw-serve`.
const CAMERA_STATE_ROUTES: bool = true;

/// Camera removal routes (`GET /cameras/{id}/removal` and `POST /cameras/{id}/remove`), turned on
/// with the removal. The same regeneration and boundary test apply.
const CAMERA_REMOVAL_ROUTES: bool = true;

/// The `use_remove_action` answers of `DELETE /cameras/{id}` and of a configuration import that
/// leaves a camera out, turned on with the commit that
/// makes the older paths refuse.
const OLDER_PATHS_REFUSE: bool = true;

struct Api {
    schemas: SchemaGenerator,
    paths: Value,
}

impl Api {
    fn schema<T: JsonSchema>(&mut self) -> Value {
        json!(self.schemas.subschema_for::<T>())
    }

    // Query DTOs are plain objects. Keep the public TS type and split its
    // properties into the individual parameters required by OpenAPI.
    fn query_fields<T: JsonSchema>(&mut self) -> Vec<Value> {
        self.schema::<T>();
        let schema = T::json_schema(&mut self.schemas).into_object();
        // All callers pass named structs with object validation.
        let object = schema.object.expect("query DTO must be an object");
        object
            .properties
            .into_iter()
            .map(|(name, s)| {
                let required = object.required.contains(&name);
                let mut schema = json!(s);
                if !required && let Some(types) = schema["type"].as_array() {
                    let present: Vec<_> = types.iter().filter(|t| **t != "null").cloned().collect();
                    if let [single] = present.as_slice() {
                        schema["type"] = single.clone();
                    }
                }
                if !required && let Some(any_of) = schema["anyOf"].as_array() {
                    let present: Vec<_> = any_of
                        .iter()
                        .filter(|branch| *branch != &json!({"type": "null"}))
                        .cloned()
                        .collect();
                    if let [Value::Object(inner)] = present.as_slice()
                        && let Some(obj) = schema.as_object_mut()
                    {
                        obj.remove("anyOf");
                        for (k, v) in inner {
                            obj.insert(k.clone(), v.clone());
                        }
                    }
                }
                if name == "limit" {
                    schema["default"] = json!(50);
                }
                json!({"in":"query","name":name,"required":required,"schema":schema})
            })
            .collect()
    }

    fn operation<Out: JsonSchema>(
        &mut self,
        method: &str,
        path: &str,
        summary: &str,
        status: &str,
        body: Option<Value>,
    ) -> &mut Value {
        let response = self.schema::<Out>();
        let error = self.schema::<ApiError>();
        let mut params = Vec::new();
        if path.contains("{id}") {
            params.push(
                json!({"name":"id","in":"path","required":true,"schema":self.schema::<Id>()}),
            );
        }
        if method == "post" {
            params.push(json!({"name":"Idempotency-Key","in":"header","required":true,"schema":self.schema::<Id>()}));
        }
        let apple = path == "/apple-push/{environment}";
        if apple {
            params.push(json!({"name":"environment","in":"path","required":true,"schema":self.schema::<ApplePushEnvironment>()}));
        }
        let revoke = matches!(path, "/devices/{id}" | "/keys/{id}");
        // A look again, a trial and a clip's link have no version: they go on by themselves.
        let unversioned = ["/reruns", "/trials", "/clip-links"]
            .iter()
            .any(|own| path.starts_with(own));
        if !apple
            && !unversioned
            && ((method == "delete" && !revoke) || (method == "put" && !path.contains("{id}")))
        {
            params.push(header("If-Match", true, "Current strong ETag"));
        }
        let mut op = json!({"summary":summary,"parameters":params,"responses":{
            status:{"description":summary,"content":{"application/json":{"schema":response}}},
            "default":{"description":"Typed request failure; see API v0 status codes","content":{"application/json":{"schema":error}}}
        }});
        if let Some(input) = body {
            op["requestBody"] =
                json!({"required":true,"content":{"application/json":{"schema":input}}});
        }
        self.paths[path][method] = op;
        &mut self.paths[path][method]
    }

    fn get<Out: JsonSchema>(&mut self, path: &str, summary: &str) {
        self.operation::<Out>("get", path, summary, "200", None);
    }

    fn get_item<Out: JsonSchema>(&mut self, path: &str, summary: &str) {
        let op = self.operation::<Item<Out>>("get", path, summary, "200", None);
        etag(op, "200");
    }

    fn list<Out: JsonSchema>(&mut self, path: &str, summary: &str) {
        self.list_with::<PageQuery, Out>(path, summary);
    }

    fn list_with<Query: JsonSchema, Out: JsonSchema>(&mut self, path: &str, summary: &str) {
        let query = self.query_fields::<Query>();
        let op = self.operation::<Page<Out>>("get", path, summary, "200", None);
        params(op, query);
    }

    fn post<In: JsonSchema, Out: JsonSchema>(&mut self, path: &str, summary: &str, status: &str) {
        let body = self.schema::<In>();
        self.operation::<Out>("post", path, summary, status, Some(body));
    }

    fn collection<In: JsonSchema, Out: JsonSchema>(&mut self, path: &str) {
        self.list::<Item<Out>>(path, &format!("List {path}"));
        self.collection_item::<In, Out>(path);
    }

    fn camera_collection<In: JsonSchema, Out: JsonSchema>(&mut self, path: &str) {
        self.list_with::<CameraItemsQuery, Item<Out>>(path, &format!("List {path}"));
        self.collection_item::<In, Out>(path);
    }

    fn collection_item<In: JsonSchema, Out: JsonSchema>(&mut self, path: &str) {
        let item = format!("{path}/{{id}}");
        self.get_item::<Out>(&item, "Read current state");
        let body = self.schema::<In>();
        let op = self.operation::<Item<Out>>(
            "put",
            &item,
            "Conditionally create or replace",
            "200",
            Some(body),
        );
        param(
            op,
            header("If-None-Match", false, "Required on create; use *"),
        );
        param(
            op,
            header(
                "If-Match",
                false,
                "Required on replace; use the current strong ETag",
            ),
        );
        op["responses"]["201"] = op["responses"]["200"].clone();
        op["responses"]["201"]["description"] = json!("Created");
        self.operation::<Deleted>("delete", &item, "Conditionally delete", "200", None);
    }
}

fn etag(op: &mut Value, status: &str) {
    op["responses"][status]["headers"]["ETag"] =
        json!({"description":"Strong quoted decimal version","schema":{"type":"string"}});
}
fn header(name: &str, required: bool, description: &str) -> Value {
    json!({"name":name,"in":"header","required":required,"description":description,"schema":{"type":"string"}})
}
fn param(op: &mut Value, p: Value) {
    // Every operation is initialized with its own parameter array above.
    op["parameters"]
        .as_array_mut()
        .expect("initialized operation parameters")
        .push(p);
}
fn params(op: &mut Value, parameters: Vec<Value>) {
    for p in parameters {
        param(op, p);
    }
}
fn set_param_schema(op: &mut Value, name: &str, key: &str, value: Value) {
    let p = op["parameters"]
        .as_array_mut()
        .expect("initialized operation parameters")
        .iter_mut()
        .find(|p| p["name"] == name)
        .expect("query parameter exists");
    p["schema"][key] = value;
}

pub(super) fn document() -> Value {
    let schemas = SchemaSettings::draft2019_09()
        .with(|s| s.definitions_path = "#/components/schemas/".into())
        .into_generator();
    let mut a = Api {
        schemas,
        paths: json!({}),
    };
    a.get::<Info>(
        "/info",
        "Read installation identity, clock and capabilities",
    );
    a.get::<ConnectionDescriptor>(
        "/connection",
        "Read the installation’s HTTPS routes and TLS pins (capability connection.v1)",
    );
    a.get::<Session>("/session", "Read current identity and effective grants");
    let logout = a.operation::<()>("post", "/logout", "Revoke the calling device", "204", None);
    logout["parameters"] = json!([]);
    logout["responses"]["204"] = json!({"description":"Device revoked","headers":{"Set-Cookie":{"description":"Clear browser session cookie","schema":{"type":"string"}}}});
    a.get::<Status>("/status", "Read administrator status");
    a.get::<ServerSettings>(
        "/server-settings",
        "Read server settings and the account email receiver (capability server.settings)",
    );
    a.get::<RemoteAccess>(
        "/remote-access",
        "Read spywake.me name, certificate and outside access status",
    );
    let change = a.schema::<PutRemoteAccess>();
    let op = a.operation::<RemoteAccess>(
        "put",
        "/remote-access",
        "Update spywake.me name and outside access settings",
        "200",
        Some(change),
    );
    op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the switch","schema":{"type":"integer"}}});
    op["parameters"] = json!([header("If-Match", true, "Current switch version")]);
    let op = a.operation::<RemoteAccessTest>(
        "post",
        "/remote-access/test",
        "Test the public address and confirm this server answers (administrator)",
        "200",
        None,
    );
    op["parameters"] = json!([]);
    let op = a.operation::<RemoteAccessEcho>(
        "get",
        "/remote-access/echo/{nonce}",
        "Prove server identity for a nonce on the public name",
        "200",
        None,
    );
    op["security"] = json!([]);
    op["parameters"] = json!([{
        "name":"nonce", "in":"path", "required":true,
        "schema":{"type":"string", "pattern":"^[0-9a-fA-F]{32}$"}
    }]);
    let code = a.schema::<RequestRemoteRecoveryCode>();
    let op = a.operation::<RemoteRecoveryCode>(
        "post",
        "/remote-access/recovery-code",
        "Claim or replace the one-time recovery code",
        "200",
        Some(code),
    );
    op["parameters"] = json!([header("If-Match", true, "Current switch version")]);
    op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the switch","schema":{"type":"integer"}}});
    let rebind = a.schema::<RebindRemoteName>();
    let op = a.operation::<ReboundRemoteAccess>(
        "post",
        "/remote-access/rebind",
        "Move an existing spywake.me name to this server",
        "200",
        Some(rebind),
    );
    op["parameters"] = json!([header("If-Match", true, "Current switch version")]);
    op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the switch","schema":{"type":"integer"}}});
    let keys = a.schema::<PutPeerKeys>();
    let op = a.operation::<PeerConnection>(
        "put",
        "/connection/peer",
        "Send the calling app's public tunnel keys (capability connection.peer.v1)",
        "200",
        Some(keys),
    );
    op["parameters"] = json!([]);
    a.get::<PeerAccess>(
        "/remote-access/peer",
        "Read whether apps can reach this server from away with no open port (administrator)",
    );
    let switch = a.schema::<PutPeerAccess>();
    let reset = "Make a new tunnel key, so that every app has to come home once (administrator)";
    for (method, path, summary, body) in [
        (
            "put",
            "/remote-access/peer",
            "Turn watching from away on or off",
            Some(switch),
        ),
        ("post", "/remote-access/peer/reset", reset, None),
    ] {
        let op = a.operation::<PeerAccess>(method, path, summary, "200", body);
        op["parameters"] = json!([header("If-Match", true, "Current switch version")]);
        op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the switch","schema":{"type":"integer"}}});
    }
    let op = a.operation::<PeerTest>(
        "post",
        "/remote-access/peer/test",
        "Connect to this server through the relay and back (administrator)",
        "200",
        None,
    );
    op["parameters"] = json!([]);
    a.get::<PlusAccess>(
        "/plus",
        "Read this server's Spywake+ (administrator, capability server.plus.v1)",
    );
    let key = a.schema::<PutPlus>();
    for (method, summary, body) in [
        (
            "put",
            "Enter a Spywake+ key, check the one in hand or take it from another server",
            Some(key),
        ),
        ("delete", "Give the Spywake+ key back and forget it", None),
    ] {
        let op = a.operation::<PlusAccess>(method, "/plus", summary, "200", body);
        op["parameters"] = json!([header("If-Match", true, "Current version of the key")]);
        op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the key","schema":{"type":"integer"}}});
    }
    a.get::<OwnName>(
        "/own-name",
        "Read the chosen spywake.me name (administrator, capability server.own_name.v1)",
    );
    let name = a.schema::<PutOwnName>();
    let check = "Ask whether a name can be had (administrator, capability server.own_name.v1)";
    let op =
        a.operation::<OwnNameCheck>("post", "/own-name/check", check, "200", Some(name.clone()));
    op["parameters"] = json!([]);
    for (method, summary, body) in [
        (
            "put",
            "Choose a name, change it or take one back",
            Some(name),
        ),
        ("delete", "Give the chosen name up", None),
    ] {
        let op = a.operation::<OwnName>(method, "/own-name", summary, "200", body);
        op["parameters"] = json!([header("If-Match", true, "Current version of the name")]);
        op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the name","schema":{"type":"integer"}}});
    }
    a.get::<DownWatch>(
        "/down-watch",
        "Read whom our service writes to when this server is down (administrator, capability server.down_watch.v1)",
    );
    let change = a.schema::<PutDownWatch>();
    let summary = "Switch the emails when this server is down on or off, or change their addresses";
    let op = a.operation::<DownWatch>("put", "/down-watch", summary, "200", Some(change));
    op["parameters"] = json!([header("If-Match", true, "Current version of the setting")]);
    op["responses"]["200"]["headers"] = json!({"X-Resource-Version":{"description":"Version of the setting","schema":{"type":"integer"}}});
    a.get::<ClipLinks>(
        "/clip-links",
        "List the clips the caller sent with a link, for an administrator everybody's (capability server.clip_links.v1)",
    );
    a.post::<NewClipLink, ClipLink>(
        "/clip-links",
        "Make a link for a stretch of a camera's recording, which needs the right to send links and to play the camera back",
        "202",
    );
    a.get::<ClipLink>("/clip-links/{id}", "How a clip and its link stand");
    a.operation::<()>(
        "delete",
        "/clip-links/{id}",
        "End a link, also one that is still being made; it stops at once",
        "204",
        None,
    );
    a.post::<RecorderCommand, Status>(
        "/recorder/actions",
        "Start, drain or restart recorder tasks",
        "202",
    );
    // Camera states: registered unconditionally so clients can build against them before the routes are served.
    a.schema::<CameraState>();
    a.schema::<PutCameraState>();
    a.schema::<RemovalCount>();
    a.schema::<Removed>();
    a.schema::<Removal>();
    if CAMERA_STATE_ROUTES {
        a.list_with::<CameraListQuery, Item<Catalog>>(
            "/catalog",
            "List authorized cameras without endpoint details",
        );
        a.list_with::<CameraListQuery, Item<Camera>>("/cameras", "List /cameras");
        a.collection_item::<PutCamera, Camera>("/cameras");
        let state = a.schema::<PutCameraState>();
        let op = a.operation::<Item<Camera>>(
            "put",
            "/cameras/{id}/state",
            "Set the camera's state: active, hidden or disabled",
            "200",
            Some(state),
        );
        param(
            op,
            header("If-Match", true, "Current strong ETag of the camera"),
        );
    } else {
        a.list::<Item<Catalog>>(
            "/catalog",
            "List authorized cameras without endpoint details",
        );
        a.collection::<PutCamera, Camera>("/cameras");
    }
    if CAMERA_REMOVAL_ROUTES {
        a.get::<RemovalCount>(
            "/cameras/{id}/removal",
            "Count what removing the camera would delete",
        );
        let op = a.operation::<Removed>(
            "post",
            "/cameras/{id}/remove",
            "Remove the camera and delete its footage and analysis",
            "200",
            None,
        );
        param(
            op,
            header(
                "If-Match",
                false,
                "Current strong ETag of the camera. Required, except on a retry that replays the stored receipt of a \
                 removal already committed with the same Idempotency-Key: that retry answers the stored result \
                 whatever its If-Match says, a missing or malformed one included. With no such receipt a missing \
                 If-Match is 428 precondition_required.",
            ),
        );
    }
    a.collection::<PutTemplate, Template>("/templates");
    a.collection::<PutStorage, Storage>("/storage");
    a.collection::<PutCredential, Credential>("/credentials");
    a.collection::<PutUser, User>("/users");
    // Notification rules and channels. Admin only; a channel's settings are write-only.
    a.collection::<NotificationRule, NotificationRule>("/notification-rules");
    a.collection::<PutNotificationChannel, NotificationChannel>("/notification-channels");
    a.post::<ChannelTest, ChannelTestResult>(
        "/notification-channels/{id}/test",
        "Send one test notification through the channel and report what the receiver answered",
        "200",
    );
    let deliveries_query = a.query_fields::<DeliveriesQuery>();
    let deliveries = a.operation::<NotificationDeliveries>(
        "get",
        "/notification-deliveries",
        "List recent notification deliveries, newest first",
        "200",
        None,
    );
    params(deliveries, deliveries_query);
    let registration = a.schema::<RegisterApplePush>();
    a.operation::<ApplePushRegistration>(
        "put",
        "/apple-push/{environment}",
        "Register or refresh the calling native device",
        "200",
        Some(registration),
    );
    let disable = a.operation::<()>(
        "delete",
        "/apple-push/{environment}",
        "Disable alerts for the calling native device",
        "204",
        None,
    );
    disable["responses"]["204"]
        .as_object_mut()
        .expect("response")
        .remove("content");
    a.get::<ApplePushTap>(
        "/apple-push/taps/{id}",
        "Resolve a notification tap for the intended device",
    );
    let picture = a.operation::<String>(
        "get",
        "/apple-push/pictures/{id}",
        "Fetch a notification's picture with the ticket from its envelope",
        "200",
        None,
    );
    picture["security"] = json!([{"notification_picture":[]}]);
    let image = json!({"schema":{"type":"string","format":"binary"}});
    picture["responses"]["200"]["content"] =
        json!({"image/jpeg":image,"image/png":image,"image/webp":image});
    picture["responses"]["200"]["headers"] = json!({
        "Cache-Control":{"required":true,"schema":{"const":"no-store"}},
        "Content-Length":{"required":true,"description":"Exact image byte count","schema":{"type":"integer","minimum":0,"maximum":1048576}},
        "X-Subject-Region":{"required":false,"description":"The part of the picture the notification is about, without room around it: x, y, width, height in fractions from the top left","schema":{"type":"string"}}
    });

    // Register analysis schemas unconditionally so clients and later packages can build against
    // them before sw-serve serves each route group.
    a.schema::<Page<Item<Zone>>>();
    a.schema::<PutZone>();
    a.schema::<Page<Item<Mask>>>();
    a.schema::<PutMask>();
    a.schema::<Item<AnalysisSettings>>();
    a.schema::<PutAnalysisSettings>();
    a.schema::<Item<CameraAnalysis>>();
    a.schema::<PutCameraAnalysis>();
    a.schema::<EffectiveAnalysis>();
    a.schema::<IncidentPage>();
    a.schema::<CameraTracks>();
    a.schema::<Activity>();
    a.schema::<ActivityDays>();
    a.schema::<Pictures>();

    if ANALYSIS_CONFIGURATION_ROUTES {
        a.camera_collection::<PutZone, Zone>("/zones");
        a.camera_collection::<PutMask, Mask>("/masks");
        let op = a.operation::<Item<AnalysisSettings>>(
            "get",
            "/analysis",
            "Read installation analysis settings",
            "200",
            None,
        );
        etag(op, "200");
        let analysis = a.schema::<PutAnalysisSettings>();
        let write_query = a.query_fields::<AnalysisWriteQuery>();
        let op = a.operation::<Item<AnalysisSettings>>(
            "put",
            "/analysis",
            "Replace installation analysis settings",
            "200",
            Some(analysis),
        );
        params(op, write_query.clone());
        a.get_item::<CameraAnalysis>(
            "/cameras/{id}/analysis",
            "Read sparse per-camera analysis overrides",
        );
        let cam_analysis = a.schema::<PutCameraAnalysis>();
        let op = a.operation::<Item<CameraAnalysis>>(
            "put",
            "/cameras/{id}/analysis",
            "Replace sparse per-camera analysis overrides",
            "200",
            Some(cam_analysis),
        );
        param(op, header("If-Match", true, "Current strong ETag"));
        params(op, write_query);
        a.get::<EffectiveAnalysis>(
            "/cameras/{id}/analysis/effective",
            "Resolve camera analysis settings and their sources",
        );
    }

    if ANALYSIS_READ_ROUTES {
        let incidents_query = a.query_fields::<IncidentsQuery>();
        let incidents = a.operation::<IncidentPage>(
            "get",
            "/incidents",
            "List incidents matching filters",
            "200",
            None,
        );
        params(incidents, incidents_query);
        set_param_schema(incidents, "order", "default", json!("desc"));
        let search_query = a.query_fields::<IncidentSearchQuery>();
        let search = a.operation::<IncidentSearchPage>(
            "get",
            "/incidents/search",
            "Find incidents by words or by another incident's pictures, best match first",
            "200",
            None,
        );
        params(search, search_query);
        let movement_query = a.query_fields::<MovementQuery>();
        let movement = a.operation::<MovementPage>(
            "get",
            "/movement",
            "List when something moved in an area of one camera's picture, whether or not it became an incident",
            "200",
            None,
        );
        params(movement, movement_query);
        a.get::<IncidentItem>("/incidents/{id}", "Read one incident");
        let track_query = a.query_fields::<TrackQuery>();
        let track = a.operation::<TrackDetail>(
            "get",
            "/tracks/{id}",
            "Read one track, optionally with samples",
            "200",
            None,
        );
        params(track, track_query);
        set_param_schema(track, "samples", "default", json!(false));
        let camera_tracks_query = a.query_fields::<CameraTracksQuery>();
        let camera_tracks = a.operation::<CameraTracks>(
            "get",
            "/cameras/{id}/tracks",
            "Read tracks and samples of one camera in a time range",
            "200",
            None,
        );
        params(camera_tracks, camera_tracks_query);
        set_param_schema(camera_tracks, "samples", "default", json!(true));
        let activity_query = a.query_fields::<ActivityQuery>();
        let activity = a.operation::<Activity>(
            "get",
            "/activity",
            "Read bucketed incident activity across cameras",
            "200",
            None,
        );
        params(activity, activity_query);
        set_param_schema(activity, "resolution_us", "minimum", json!(60_000_000));
        let activity_days_query = a.query_fields::<ActivityDaysQuery>();
        let activity_days = a.operation::<ActivityDays>(
            "get",
            "/activity/days",
            "Read incident counts per local calendar day",
            "200",
            None,
        );
        params(activity_days, activity_days_query);
        set_param_schema(activity_days, "from", "format", json!("date"));
        set_param_schema(activity_days, "to", "format", json!("date"));
    }

    if ANALYSIS_IMAGE_ROUTES {
        let if_none_match = || {
            header(
                "If-None-Match",
                false,
                "Optional ETag list for conditional GET (304 Not Modified)",
            )
        };

        let snapshot_query = a.query_fields::<SnapshotImageQuery>();
        let snapshot_img = a.operation::<String>(
            "get",
            "/snapshots/{id}",
            "Read an immutable incident snapshot image",
            "200",
            None,
        );
        param(snapshot_img, if_none_match());
        params(snapshot_img, snapshot_query);
        set_param_schema(snapshot_img, "width", "minimum", json!(1));
        snapshot_img["responses"]["200"]["content"] =
            json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
        let snapshot_cache = json!({"required":true,"description":"Immutable only when the answer can never change for its URL: the subject crop, a width above 640 (the main-stream rendition, capability snapshots.main, or an original stored that wide), or an explicit width at or below the width served. Any other answer (no width, a width past every stored width, or one above 640 that is not the rendition) is revalidated by its strong ETag","schema":{"enum":["private, max-age=31536000, immutable","private, no-cache"]}});
        let snapshot_etag = json!({"required":true,"description":"Strong quoted ETag of the snapshot id, `subject` when the crop was asked for, and the served width","schema":{"type":"string"}});
        let snapshot_rendition = json!({"required":false,"description":"Capability snapshots.main, on answers to a width above 640 without crop: `main` when the body is the snapshot's main-stream rendition; otherwise the body is the largest of the snapshot's own widths and this says why: `pending` (being made, ask again), `footage_gone` (no buffer or storage location holds that moment of the main stream), `none` (it cannot be made)","schema":{"enum":["main","pending","footage_gone","none"]}});
        snapshot_img["responses"]["200"]["headers"]["Cache-Control"] = snapshot_cache.clone();
        snapshot_img["responses"]["200"]["headers"]["ETag"] = snapshot_etag.clone();
        snapshot_img["responses"]["200"]["headers"]["X-Snapshot-Rendition"] =
            snapshot_rendition.clone();
        snapshot_img["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}});
        snapshot_img["responses"]["304"] = json!({
            "description": "Not Modified when If-None-Match matches the snapshot ETag",
            "headers": {
                "Cache-Control": snapshot_cache,
                "ETag": snapshot_etag,
                "X-Snapshot-Rendition": snapshot_rendition
            }
        });

        let picture_query = a.query_fields::<PictureQuery>();
        let picture = a.operation::<String>(
            "get",
            "/cameras/{id}/picture",
            "Read the preview picture nearest a timestamp within tolerance",
            "200",
            None,
        );
        param(picture, if_none_match());
        params(picture, picture_query);
        set_param_schema(picture, "width", "minimum", json!(1));
        set_param_schema(picture, "tolerance_us", "minimum", json!(0));
        set_param_schema(picture, "tolerance_us", "maximum", json!(300_000_000));
        set_param_schema(picture, "tolerance_us", "default", json!(15_000_000));
        picture["responses"]["200"]["content"] =
            json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
        let picture_us = json!({"required":true,"schema":{"$ref":"#/components/schemas/TimeUs"}});
        let picture_cache = json!({
            "required": true,
            "description": "private, max-age=604800 on an exact hit (X-Picture-Us equals at_us); private, no-cache when a nearest picture is returned",
            "schema": {"enum": ["private, max-age=604800", "private, no-cache"]}
        });
        let picture_etag = json!({"required":true,"description":"Strong quoted ETag of the camera id, served timestamp, served width and first 16 hex digits of the SHA-256 of the image bytes","schema":{"type":"string"}});
        picture["responses"]["200"]["headers"]["X-Picture-Us"] = picture_us.clone();
        picture["responses"]["200"]["headers"]["Cache-Control"] = picture_cache.clone();
        picture["responses"]["200"]["headers"]["ETag"] = picture_etag.clone();
        picture["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}});
        picture["responses"]["304"] = json!({
            "description": "Not Modified when If-None-Match matches the picture ETag",
            "headers": {
                "X-Picture-Us": picture_us,
                "Cache-Control": picture_cache,
                "ETag": picture_etag
            }
        });

        let pictures_query = a.query_fields::<PicturesQuery>();
        let pictures = a.operation::<Pictures>(
            "get",
            "/cameras/{id}/pictures",
            "List timestamps of stored preview pictures in a range",
            "200",
            None,
        );
        param(pictures, if_none_match());
        params(pictures, pictures_query);
        set_param_schema(pictures, "limit", "default", json!(500));
        let pictures_cache = json!({"required":true,"schema":{"const":"private, no-cache"}});
        let pictures_etag = json!({"required":true,"description":"Strong quoted ETag from the first 32 hex digits of the SHA-256 of the JSON body","schema":{"type":"string"}});
        pictures["responses"]["200"]["headers"]["Cache-Control"] = pictures_cache.clone();
        pictures["responses"]["200"]["headers"]["ETag"] = pictures_etag.clone();
        pictures["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact JSON response byte count","schema":{"type":"integer","minimum":0}});
        pictures["responses"]["304"] = json!({
            "description": "Not Modified when If-None-Match matches the pictures list ETag",
            "headers": {
                "Cache-Control": pictures_cache,
                "ETag": pictures_etag
            }
        });

        // Capability stills.timed.
        let stills_query = a.query_fields::<TimedStillsQuery>();
        let stills_list = a.operation::<Page<TimedStill>>(
            "get",
            "/cameras/{id}/stills",
            "List stored full-size timed stills for a camera in [from, to), oldest first (capability stills.timed)",
            "200",
            None,
        );
        params(stills_list, stills_query);
        set_param_schema(stills_list, "limit", "minimum", json!(1));
        set_param_schema(stills_list, "limit", "maximum", json!(500));
        set_param_schema(stills_list, "limit", "default", json!(50));
        stills_list["responses"]["200"]["headers"]["Cache-Control"] =
            json!({"required":true,"schema":{"const":"private, no-cache"}});

        let still_us = json!({"required":true,"schema":{"$ref":"#/components/schemas/TimeUs"}});
        let still_etag = json!({"required":true,"description":"Strong quoted ETag of the timed still","schema":{"type":"string"}});
        let still_immutable =
            json!({"required":true,"schema":{"const":"private, max-age=31536000, immutable"}});
        let still_nearest_cache = json!({
            "required": true,
            "description": "private, max-age=31536000, immutable on an exact hit (X-Still-Us equals t); private, no-cache when a nearest still is returned",
            "schema": {"enum": ["private, max-age=31536000, immutable", "private, no-cache"]}
        });

        let nearest_query = a.query_fields::<TimedStillNearestQuery>();
        let still_nearest = a.operation::<String>(
            "get",
            "/cameras/{id}/stills/nearest",
            "Read the timed still nearest to t within one cadence step of the camera's timed-still interval (capability stills.timed)",
            "200",
            None,
        );
        param(still_nearest, if_none_match());
        params(still_nearest, nearest_query);
        still_nearest["responses"]["200"]["content"] =
            json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
        still_nearest["responses"]["200"]["headers"]["X-Still-Us"] = still_us.clone();
        still_nearest["responses"]["200"]["headers"]["Cache-Control"] = still_nearest_cache.clone();
        still_nearest["responses"]["200"]["headers"]["ETag"] = still_etag.clone();
        still_nearest["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}});
        still_nearest["responses"]["304"] = json!({
            "description": "Not Modified when If-None-Match matches the timed still ETag",
            "headers": {
                "X-Still-Us": still_us.clone(),
                "Cache-Control": still_nearest_cache,
                "ETag": still_etag.clone()
            }
        });

        let time_us_schema = a.schema::<TimeUs>();
        let still_get = a.operation::<String>(
            "get",
            "/cameras/{id}/stills/{time_us}",
            "Read a stored full-size timed still by its exact timestamp (capability stills.timed)",
            "200",
            None,
        );
        param(
            still_get,
            json!({"name":"time_us","in":"path","required":true,"schema":time_us_schema}),
        );
        param(still_get, if_none_match());
        still_get["responses"]["200"]["content"] =
            json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
        still_get["responses"]["200"]["headers"]["X-Still-Us"] = still_us.clone();
        still_get["responses"]["200"]["headers"]["Cache-Control"] = still_immutable.clone();
        still_get["responses"]["200"]["headers"]["ETag"] = still_etag.clone();
        still_get["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}});
        still_get["responses"]["304"] = json!({
            "description": "Not Modified when If-None-Match matches the timed still ETag",
            "headers": {
                "X-Still-Us": still_us,
                "Cache-Control": still_immutable,
                "ETag": still_etag
            }
        });
    }
    a.get_item::<Health>(
        "/cameras/{id}/health",
        "Read current measured camera health",
    );
    {
        // Capability cameras.frame (preview frames).
        let error = a.schema::<ApiError>();
        let frame = a.operation::<String>(
            "get",
            "/cameras/{id}/frame",
            "Read a picture decoded from the newest key picture of the camera's video, while it is sending (capability cameras.frame)",
            "200",
            None,
        );
        frame["responses"]["200"]["content"] =
            json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
        frame["responses"]["200"]["headers"] = json!({
            "X-Frame-Us": {"required":true,"description":"When the key picture the frame was decoded from was taken, on the server timeline; not limited in age (the newest key picture of a stream that sent a picture in the last 5 s)","schema":{"$ref":"#/components/schemas/TimeUs"}},
            "X-Frame-Stream": {"description":"Profile that supplied the key picture","schema":{"enum":["main","sub"]}},
            "X-Frame-Source-Width": {"description":"Coded width of the key picture","schema":{"type":"integer","minimum":1}},
            "X-Frame-Source-Height": {"description":"Coded height of the key picture","schema":{"type":"integer","minimum":1}},
            "Cache-Control": {"required":true,"description":"Never stored: every read passes the grant and lifecycle checks","schema":{"enum":["no-store"]}},
            "Content-Length": {"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}}
        });
        for (status, description) in [
            (
                "404",
                "not_found for an unknown, removed or concealed camera (one the caller has no live grant on), and for one with ingest off or no stream",
            ),
            (
                "409",
                "camera_disabled while the camera is Disabled, or when it was disabled while the request waited for its frame; no_frame when there is no recent frame: the stream sent no picture in the last 5 s (checked again before the answer), has no key picture yet, could not be decoded (an HEVC stream that allows reordered pictures), or was not ready within 5 s, or the server has no decoder (it then does not advertise cameras.frame)",
            ),
        ] {
            frame["responses"][status] = json!({"description":description,"content":{"application/json":{"schema":error.clone()}}});
        }
    }
    {
        // Capability cameras.enhance.
        let error = a.schema::<ApiError>();
        let query = a.query_fields::<EnhancedQuery>();
        let enhanced = a.operation::<String>(
            "get",
            "/cameras/{id}/enhanced",
            "Read a part of a recorded picture, enlarged by a model on the server (playback grant; capability cameras.enhance)",
            "200",
            None,
        );
        params(enhanced, query);
        enhanced["responses"]["200"]["content"] =
            json!({"image/jpeg":{"schema":{"type":"string","format":"binary"}}});
        enhanced["responses"]["200"]["headers"] = json!({
            "X-Picture-Us": {"required":true,"description":"When the recorded picture was taken, on the server timeline","schema":{"$ref":"#/components/schemas/TimeUs"}},
            "X-Picture-Stream": {"required":true,"description":"The stream it was recorded from: main wherever that has the moment","schema":{"enum":["main","sub"]}},
            "X-Enhanced-Part": {"required":true,"description":"The part really used, whole pixels of the recorded picture, as x,y,w,h in fractions of it: the body is placed here","schema":{"type":"string"}},
            "X-Enhanced-Size": {"required":true,"description":"The body's size in pixels, as WIDTHxHEIGHT: between 2 and 4 times the part, by how large the whole picture is, and at most 3840 on the longer side. No wider than shown_width when that is given, or 1280 where it is less","schema":{"type":"string"}},
            "Cache-Control": {"required":true,"description":"Never stored: every read passes the grant and lifecycle checks","schema":{"enum":["no-store"]}},
            "Content-Length": {"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}}
        });
        for (status, description) in [
            (
                "404",
                "not_found for an unknown, removed or concealed camera (one the caller has no playback grant on)",
            ),
            (
                "409",
                "camera_disabled while the camera is Disabled; footage_gone when neither stream's video of the moment is kept; enhance_preparing while the server fetches the model, which it does once (ask again in a second or two); enhance_no_model when it could not be fetched, which needs the internet (the next ask tries again)",
            ),
            (
                "413",
                "too_large when the part holds more than 1920 of the recorded picture's pixels either way",
            ),
            (
                "422",
                "invalid_value for a part that is not inside the picture; unsupported_feature on a server without the capability",
            ),
            (
                "429",
                "rate_limited when four requests wait already, with Retry-After",
            ),
        ] {
            enhanced["responses"][status] = json!({"description":description,"content":{"application/json":{"schema":error.clone()}}});
        }
    }
    {
        // Capability cameras.enhance_sent.
        let error = a.schema::<ApiError>();
        let query = a.query_fields::<EnhancedQuery>();
        let enhanced = a.operation::<String>(
            "post",
            "/cameras/{id}/enhanced",
            "Enlarge a part of a live picture, which the client sends, by a model on the server (live grant; capability cameras.enhance_sent). Nothing sent is stored",
            "200",
            None,
        );
        params(enhanced, query);
        enhanced["requestBody"] = json!({"required":true,"content":{"image/jpeg":{"schema":{"type":"string","format":"binary","description":"The part in the picture's own pixels, at most 1920 either way and 6 MiB. Empty only to ask whether the model is there"}}}});
        enhanced["responses"]["200"]["content"] =
            json!({"image/jpeg":{"schema":{"type":"string","format":"binary"}}});
        enhanced["responses"]["200"]["headers"] = json!({
            "X-Picture-Us": {"required":true,"description":"at_us, as it was sent","schema":{"$ref":"#/components/schemas/TimeUs"}},
            "X-Picture-Stream": {"required":true,"description":"Always main","schema":{"enum":["main"]}},
            "X-Enhanced-Part": {"required":true,"description":"x, y, w and h, as they were sent","schema":{"type":"string"}},
            "X-Enhanced-Size": {"required":true,"description":"The body's size in pixels, as WIDTHxHEIGHT","schema":{"type":"string"}},
            "Cache-Control": {"required":true,"description":"Never stored","schema":{"enum":["no-store"]}},
            "Content-Length": {"required":true,"description":"Exact encoded image byte count","schema":{"type":"integer","minimum":0}}
        });
        for (status, description) in [
            (
                "404",
                "not_found for an unknown, removed or concealed camera (one the caller has no live grant on)",
            ),
            (
                "409",
                "camera_disabled while the camera is Disabled; enhance_preparing and enhance_no_model as for GET",
            ),
            ("413", "too_large when the body has more than 6 MiB"),
            (
                "422",
                "invalid_value for a body that is not a JPEG file of at most 1920 pixels either way, or a part that is not inside the picture; unsupported_feature on a server without the capability",
            ),
            (
                "429",
                "rate_limited when four requests wait already, with Retry-After",
            ),
        ] {
            enhanced["responses"][status] = json!({"description":description,"content":{"application/json":{"schema":error.clone()}}});
        }
        enhanced["responses"]["204"] =
            json!({"description":"The body was empty and the model is there: send the part"});
    }
    {
        // Capability cameras.sound_levels.
        let error = a.schema::<ApiError>();
        a.get::<SoundLevels>(
            "/cameras/{id}/sound-levels",
            "Read a camera's own sound settings from the camera (admin; capability cameras.sound_levels)",
        );
        let body = a.schema::<SoundLevels>();
        a.operation::<SoundLevels>(
            "put",
            "/cameras/{id}/sound-levels",
            "Change one of a camera's own sound settings and read it back (admin; capability cameras.sound_levels)",
            "200",
            Some(body),
        );
        for method in ["get", "put"] {
            a.paths["/cameras/{id}/sound-levels"][method]["responses"]["409"] = json!({
                "description": "camera_unavailable when the camera doesn't answer or the server can't sign in to it; on PUT also camera_refused when the camera has no such setting or doesn't accept the change",
                "content": {"application/json": {"schema": error.clone()}},
            });
        }
    }
    let query = a.query_fields::<SoundCoverageQuery>();
    let sound = a.operation::<SoundCoverage>(
        "get",
        "/cameras/{id}/sound/coverage",
        "Where a stream has recorded sound (needs the rights to play the camera back and to hear it; capability media.sound.recorded)",
        "200",
        None,
    );
    params(sound, query);
    a.operation::<()>(
        "post",
        "/cameras/{id}/sound/delete",
        "Delete the sound recorded so far, of both streams, and keep the video (admin; capability media.sound.recorded). It goes on in the background",
        "202",
        None,
    );
    a.get::<EffectivePolicy>(
        "/cameras/{id}/effective",
        "Resolve policy and origin for each leaf",
    );
    let op = a.operation::<Item<Profiles<Vec<ReadSetting>>>>(
        "get",
        "/defaults",
        "Read complete server defaults",
        "200",
        None,
    );
    etag(op, "200");
    let defaults = a.schema::<PutProfiles<Vec<Setting>>>();
    a.operation::<Item<Profiles<Vec<ReadSetting>>>>(
        "put",
        "/defaults",
        "Replace complete server defaults",
        "200",
        Some(defaults),
    );
    // Viewing and the camera order.
    a.get_item::<Viewing>(
        "/viewing",
        "Read how events, boxes and camera text are shown on every device",
    );
    let viewing = a.schema::<PutViewing>();
    a.operation::<Item<Viewing>>(
        "put",
        "/viewing",
        "Replace how events, boxes and camera text are shown on every device (admin)",
        "200",
        Some(viewing),
    );
    a.get_item::<CameraOrder>(
        "/camera-order",
        "Read the camera order: the whole order for an admin, the caller's own cameras for anyone else; the version is a hash of the list answered, compared only for equality",
    );
    let order = a.schema::<PutCameraOrder>();
    a.operation::<Item<CameraOrder>>(
        "put",
        "/camera-order",
        "Replace the whole camera order (admin); answers the canonical order",
        "200",
        Some(order),
    );
    // Copies of events (backup.v1). Admin only.
    a.get_item::<BackupSettings>("/backup", "Read which events are copied elsewhere (admin)");
    let backup = a.schema::<BackupSettings>();
    a.operation::<Item<BackupSettings>>(
        "put",
        "/backup",
        "Replace which events are copied elsewhere (admin)",
        "200",
        Some(backup),
    );
    a.collection::<PutBackupPlace, BackupPlace>("/backup-places");
    a.post::<TestBackupPlace, BackupPlaceTest>(
        "/backup-places/{id}/test",
        "Try online storage out before it is saved, and answer what it showed",
        "200",
    );
    a.operation::<BackupKey>(
        "post",
        "/backup-key",
        "Make a backup key and answer with it once",
        "201",
        None,
    );
    a.post::<ConfirmBackupKey, BackupKeyMade>(
        "/backup-key/confirm",
        "Lock online copies to the key made last, once its last eight letters are typed",
        "200",
    );
    a.post::<TryBackupPlace, BackupPlaceStatus>(
        "/backup-places/{id}/try",
        "Try a place again at once and answer its status so far",
        "202",
    );
    // Home and Away (modes.v1).
    a.get_item::<ModeState>(
        "/mode",
        "Read whether it is Home or Away, who switched last, and whether the caller may switch (everybody signed in)",
    );
    let mode = a.schema::<PutMode>();
    let switch = a.operation::<Item<ModeState>>(
        "put",
        "/mode",
        "Switch between Home and Away: administrators, and people with can_switch_mode; Away begins five minutes later unless now is set",
        "200",
        Some(mode),
    );
    // The last one to press wins: there is no version to match.
    switch["parameters"] = json!([]);
    a.list::<ModeSwitch>(
        "/mode/switches",
        "The switches between Home and Away of the last 90 days, newest first (admin)",
    );
    a.list::<Talk>(
        "/cameras/{id}/talks",
        "Who has talked through the camera in the last 90 days, newest first (admin, capability camera.talk)",
    );
    let check = a.operation::<SpeakerHealth>(
        "post",
        "/cameras/{id}/speaker/check",
        "Ask the camera now whether it has a speaker; nothing sounds (admin, capability camera.talk)",
        "200",
        None,
    );
    // Asked twice it only answers twice.
    check["parameters"]
        .as_array_mut()
        .expect("initialized operation parameters")
        .retain(|p| p["name"] != "Idempotency-Key");
    a.post::<CopySettings, Vec<Item<Camera>>>(
        "/settings/copy",
        "Copy effective sections atomically",
        "200",
    );
    a.post::<RetentionChange, RetentionPreview>(
        "/retention-previews",
        "Estimate what a change that may shorten retention would make the clean-up delete, writing nothing (admin, capability retention.preview)",
        "201",
    );
    // The write's own answer: the defaults' item, a preset's or a camera's, or for a copy each target camera's.
    let applied = json!({"type":"array","items":{"anyOf":[
        a.schema::<Item<Profiles<Vec<ReadSetting>>>>(),
        a.schema::<Item<Template>>(),
        a.schema::<Item<Camera>>(),
    ]}});
    let op = a.operation::<Vec<Item<Camera>>>(
        "post",
        "/retention-previews/{id}/apply",
        "Make the previewed change through the write it stands for; answers that write's items (admin, capability retention.preview)",
        "200",
        None,
    );
    op["responses"]["200"]["content"]["application/json"]["schema"] = applied;
    a.post::<Discover, Item<Discovery>>("/discoveries", "Start LAN discovery", "202");
    a.get_item::<Discovery>("/discoveries/{id}", "Poll discovery job");
    a.post::<AddCandidates, Vec<AddedCamera>>(
        "/discoveries/{id}/add",
        "Add selected discovered cameras",
        "200",
    );
    a.post::<PutPlanVideo, Item<VideoPlan>>(
        "/video-plans",
        "Preview camera hardware changes",
        "201",
    );
    a.get_item::<VideoPlan>("/video-plans/{id}", "Read plan and verification outcomes");
    a.operation::<Item<VideoPlan>>(
        "post",
        "/video-plans/{id}/apply",
        "Apply and verify reviewed changes",
        "202",
        None,
    );
    let save_own = a.schema::<SaveOwnVideo>();
    let op = a.operation::<Item<VideoPlan>>(
        "post",
        "/video-plans/{id}/save-own",
        "Save a reviewed target's applied values as the camera's own",
        "200",
        Some(save_own),
    );
    param(
        op,
        header(
            "If-Match",
            true,
            "The strong ETag of the camera item the person reviewed",
        ),
    );
    let paging = a.query_fields::<PageQuery>();
    let range = a.query_fields::<RangeQuery>();
    let coverage = a.operation::<Page<Range>>(
        "get",
        "/cameras/{id}/coverage",
        "List playable intervals",
        "200",
        None,
    );
    params(coverage, paging.clone());
    params(coverage, range.clone());
    let summary = a.query_fields::<CoverageSummaryQuery>();
    let op = a.operation::<CoverageSummary>(
        "get",
        "/coverage",
        "Coverage of several cameras and streams at a coarse resolution",
        "200",
        None,
    );
    params(op, summary);
    let export_query = a.query_fields::<ExportQuery>();
    let export = a.operation::<String>(
        "get",
        "/cameras/{id}/export",
        "Export one contiguous MP4 range",
        "200",
        None,
    );
    params(export, export_query);
    export["responses"]["200"]["content"] =
        json!({"video/mp4":{"schema":{"type":"string","format":"binary"}}});
    for h in ["X-Start-Us", "X-End-Us"] {
        export["responses"]["200"]["headers"][h] =
            json!({"required":true,"schema":{"$ref":"#/components/schemas/TimeUs"}});
    }
    export["responses"]["200"]["headers"]["X-Sound"] = json!({"required":false,"description":"With sound=1 only: included, none (none was recorded there) or withheld (the caller may not hear the camera, and the file is without)","schema":{"enum":["included","none","withheld"]}});
    export["responses"]["200"]["headers"]["X-Gaps"] = json!({"required":false,"description":"With gaps=skip only: the requested time left out of the file, as start_us-end_us pairs, comma-separated and in order; empty when nothing was left out","schema":{"type":"string"}});
    export["responses"]["200"]["headers"]["Content-Length"] = json!({"required":true,"description":"Exact complete fMP4 byte count","schema":{"type":"integer","minimum":0}});
    let import = a.schema::<PutBackup>();
    let backup = a.schema::<Backup>();
    let configuration_query = a.query_fields::<ConfigurationQuery>();
    for method in ["get", "put"] {
        let op = a.operation::<Backup>(
            method,
            "/configuration",
            "Read or replace portable TOML configuration",
            "200",
            None,
        );
        if method == "get" && CAMERA_STATE_ROUTES {
            params(op, configuration_query.clone());
        }
        let toml =
            json!({"application/toml":{"schema":{"type":"string"},"x-decoded-schema":backup}});
        op["responses"]["200"]["content"] = toml.clone();
        if method == "put" {
            op["requestBody"] = json!({"required":true,"content":{"application/toml":{"schema":{"type":"string"},"x-decoded-schema":import}}});
        } else {
            etag(op, "200");
        }
    }
    // The import preview: a settings file checked against the configuration with nothing written.
    a.post::<NewTrial, Trial>(
        "/trials",
        "Work out what a zone, a mask, a higher confidence or an alert rule would have done to a day that has been, saving nothing (admin, capability analysis.trials.v1). The answer is finished, or with `video` goes on in the background. It takes the place of the last trial of the same thing from this device",
        "200",
    );
    a.get::<Trial>("/trials/{id}", "Read a trial again, as it is now (admin)");
    a.operation::<Trial>(
        "put",
        "/trials/{id}/paused",
        "Pause a trial's look at the day's video, or let it go on (admin, capability analysis.checks.v1)",
        "200",
        Some(json!({"type":"boolean"})),
    );
    a.operation::<()>(
        "delete",
        "/trials/{id}",
        "Forget a trial, and end its look at the video if that still goes on (admin)",
        "204",
        None,
    );
    let key =
        json!({"name":"Idempotency-Key","in":"header","required":true,"schema":a.schema::<Id>()});
    for (path, method) in [("/trials/{id}/paused", "put"), ("/trials/{id}", "delete")] {
        param(&mut a.paths[path][method], key.clone());
    }
    let trial_query = a.query_fields::<TrialEventsQuery>();
    let trial_events = a.operation::<TrialEvents>(
        "get",
        "/trials/{id}/events",
        "Read a trial's events or alerts with what the change does to each, in time order (admin)",
        "200",
        None,
    );
    params(trial_events, trial_query);
    let picture_id = a.schema::<Id>();
    let trial_picture = a.operation::<String>(
        "get",
        "/trials/{id}/pictures/{picture}",
        "Read the picture of an event only a trial's look at the video found (admin, capability analysis.checks.v1)",
        "200",
        None,
    );
    param(
        trial_picture,
        json!({"name":"picture","in":"path","required":true,"schema":picture_id}),
    );
    trial_picture["responses"]["200"]["content"] =
        json!({"image/webp":{"schema":{"type":"string","format":"binary"}}});
    a.get::<Reruns>(
        "/reruns",
        "Every look again at kept video the server still knows of, the newest first, and one worth offering after the cameras got another model (admin, capability analysis.reruns.v1)",
    );
    a.post::<NewRerun, Rerun>(
        "/reruns",
        "Look again at kept video with the model the cameras run on now, in the background, behind those asked for before; what is found and isn't there is added to the events with `found_later`, and no alert is sent for it (admin). Asked again for the same while it goes on, the answer is the one there is",
        "202",
    );
    let video_query = a.query_fields::<RerunVideoQuery>();
    let video = a.operation::<RerunVideo>(
        "get",
        "/reruns/video",
        "Which days have kept video to look at again, and about how long that takes (admin)",
        "200",
        None,
    );
    params(video, video_query);
    a.get::<Rerun>("/reruns/{id}", "How a look again stands (admin)");
    a.operation::<Rerun>(
        "put",
        "/reruns/{id}/paused",
        "Pause a look again, or let it go on (admin). It stays paused when the server starts again",
        "200",
        Some(json!({"type":"boolean"})),
    );
    a.operation::<Rerun>(
        "post",
        "/reruns/{id}/stop",
        "End a look again; what it has added stays (admin)",
        "200",
        None,
    );
    a.operation::<()>(
        "delete",
        "/reruns/{id}",
        "End a look again and take away every event it added, and nothing else (admin). It is listed as `taking_away` until that is done",
        "204",
        None,
    );
    a.operation::<()>(
        "put",
        "/reruns/declined",
        "Don't offer a look again with this model (`name@version`) any more (admin)",
        "204",
        Some(json!({"type":"string"})),
    );
    let preview = a.operation::<ImportPreview>(
        "post",
        "/config/import-preview",
        "Check a settings file against the configuration and answer what importing it would change, writing nothing (admin, capability config.import_preview)",
        "200",
        None,
    );
    param(
        preview,
        header(
            "If-Match",
            true,
            "The configuration ETag being compared with (GET /configuration's); the import is PUT /configuration with the same If-Match. Required: 428 precondition_required without it, If-None-Match is not accepted. The Idempotency-Key's receipt is bound to it",
        ),
    );
    preview["requestBody"] = json!({"required":true,"description":"The settings file, as PUT /configuration takes it: at most 2 MiB","content":{"application/toml":{"schema":{"type":"string"},"x-decoded-schema":import}}});
    a.post::<IssuePairing, Invitation>("/pairings", "Issue a single-use device invitation", "201");
    a.post::<Redeem, IssuedToken>(
        "/pairings/redeem",
        "Redeem invitation for bearer or browser device",
        "201",
    );
    a.paths["/pairings/redeem"]["post"]["security"] = json!([]);
    a.paths["/pairings/redeem"]["post"]["responses"]["201"]["headers"]["Set-Cookie"] =
        json!({"description":"Only for cookie delivery","schema":{"type":"string"}});
    let visit = a.schema::<StartVisit>();
    let op = a.operation::<IssuedToken>(
        "post",
        "/visits",
        "Begin a visit of a day to a demo server, without an account. Every other server answers 404",
        "201",
        Some(visit),
    );
    op["security"] = json!([]);
    op["parameters"] = json!([header("Origin", false, "Required for cookie delivery")]);
    op["responses"]["201"]["headers"]["Set-Cookie"] =
        json!({"description":"Only for cookie delivery","schema":{"type":"string"}});
    let sign_in = a.schema::<PasswordSignIn>();
    let challenge = a.schema::<SignInChallenge>();
    let verify = a.schema::<VerifySignIn>();
    let local_ticket = a.schema::<RedeemLocalTicket>();
    let complete = a.schema::<CompletePassword>();
    let forgot = a.schema::<ForgotPassword>();
    let password = a.schema::<SetPassword>();
    let sender = a.schema::<AccountEmailSender>();
    let account_error = a.schema::<ApiError>();
    for (path, body, summary) in [
        (
            "/sign-in",
            sign_in,
            "Sign a device in with email and password",
        ),
        (
            "/sign-in/verify",
            verify,
            "Finish sign-in with an emailed code",
        ),
        (
            "/sign-in/local-ticket",
            local_ticket,
            "Exchange a sign-in ticket from the owner's socket or an app for a browser session",
        ),
        (
            "/password/complete",
            complete,
            "Set a password from an email link and sign in",
        ),
    ] {
        let op = a.operation::<IssuedToken>("post", path, summary, "201", Some(body));
        op["security"] = json!([]);
        op["parameters"] = json!([header(
            "Origin",
            matches!(path, "/password/complete" | "/sign-in/local-ticket"),
            "Required for cookie delivery"
        )]);
        op["responses"]["201"]["headers"]["Set-Cookie"] =
            json!({"description":"Only for cookie delivery","schema":{"type":"string"}});
        op["responses"]["401"] = json!({
            "description": "The supplied sign-in credential did not work",
            "content": {"application/json": {"schema": account_error}},
        });
        if path == "/sign-in/local-ticket" {
            op["responses"]["204"] = json!({
                "description": "The ticket was consumed and the current browser session was kept",
            });
            op["responses"]["409"] = json!({
                "description": "An app's ticket was consumed, and the browser stays signed in to another account: conflict with reason signed_in_as_another",
                "content": {"application/json": {"schema": account_error}},
            });
        }
        if path == "/sign-in" {
            op["responses"]["409"] = json!({
                "description": "Account email is unavailable or could not be sent",
                "content": {"application/json": {"schema": account_error}},
            });
            op["responses"]["202"] = json!({
                "description": "Enter the code sent to the account email",
                "content": {"application/json": {"schema": challenge}},
            });
        }
    }
    for (method, path, body, summary, status) in [
        (
            "post",
            "/password/forgot",
            Some(forgot),
            "Request a password reset email",
            "202",
        ),
        (
            "put",
            "/users/{id}/password",
            Some(password),
            "Set a person's password",
            "204",
        ),
        (
            "post",
            "/users/{id}/password/setup",
            None,
            "Send a password setup email",
            "204",
        ),
        (
            "put",
            "/server-settings/account-email",
            Some(sender),
            "Select the account email receiver",
            "204",
        ),
    ] {
        let op = a.operation::<()>(method, path, summary, status, body);
        if let Some(parameters) = op["parameters"].as_array_mut() {
            parameters.retain(|parameter| parameter["in"] == "path");
        }
        op["responses"][status] = json!({"description": summary});
        if path == "/password/forgot" {
            op["security"] = json!([]);
        }
    }
    let ticket = a.operation::<BrowserTicket>(
        "post",
        "/sign-in/browser-ticket",
        "Ask for a ticket that signs a browser in from an app (an admin's device with its bearer secret, capability sign_in.browser_ticket.v1)",
        "201",
        None,
    );
    ticket["parameters"] = json!([]);
    ticket["responses"]["403"] = json!({
        "description": "Not the bearer secret of an administrator's device",
        "content": {"application/json": {"schema": account_error}},
    });
    ticket["responses"]["429"] = json!({
        "description": "The device asked too often, or too many tickets are waiting",
        "content": {"application/json": {"schema": account_error}},
    });
    a.post::<IssueKey, IssuedToken>("/keys", "Issue a scoped integration key", "201");
    for path in ["/devices", "/keys"] {
        a.list::<Item<PrincipalToken>>(path, "List authorized credential metadata");
        a.operation::<Deleted>(
            "delete",
            &format!("{path}/{{id}}"),
            "Revoke credential immediately",
            "200",
            None,
        );
    }
    let snapshot = a.operation::<Snapshot>(
        "get",
        "/snapshot",
        "Read a page at one authorized snapshot cut",
        "200",
        None,
    );
    params(snapshot, paging);
    let event = a.schema::<Event>();
    let resume = a.query_fields::<Resume>();
    let events = a.operation::<String>(
        "get",
        "/events",
        "Upgrade to resumable event stream",
        "101",
        None,
    );
    events["responses"]["101"] =
        json!({"description":"Switch to sw.events.v0","x-server-message":event});
    params(events, resume);
    let connection = a.query_fields::<MediaConnection>();
    let subscriptions = a.schema::<Subscriptions>();
    let command = a.schema::<MediaCommand>();
    let reply = a.schema::<MediaReply>();
    let media = a.operation::<String>(
        "get",
        "/media",
        "Upgrade with initial media subscriptions",
        "101",
        None,
    );
    params(media, connection);
    media["responses"]["101"] = json!({"description":"Switch to sw.media.v0. An upgrade for a new instance past the credential's cap (/info.limits.media_instances_per_credential) is switched and closed at once with code 4429 and reason media_instances_per_credential, before any other message: it takes no slot. Other caps answer HTTP 429","x-client-text":command,"x-server-text":reply});
    param(
        media,
        json!({"in":"query","name":"initial","required":true,"description":"Percent-encoded compact subscriptions JSON, at most 4096 decoded bytes","content":{"application/json":{"schema":subscriptions}}}),
    );
    let command = a.schema::<TalkCommand>();
    let reply = a.schema::<TalkReply>();
    let talk = a.operation::<String>(
        "get",
        "/cameras/{id}/talk",
        "Upgrade to talk through the camera's speaker (capability camera.talk)",
        "101",
        None,
    );
    talk["responses"]["101"] = json!({"description":"Switch to sw.talk.v0. A binary message from the client is one block of voice: when its first sample was taken (i64, microseconds, most significant byte first), then 80 to 1600 samples of 16-bit PCM at 16 kHz in one channel, least significant byte first","x-client-text":command,"x-server-text":reply});
    for (path, protocol) in [
        ("/media", "sw.media.v0"),
        ("/events", "sw.events.v0"),
        ("/cameras/{id}/talk", TALK_PROTOCOL),
    ] {
        param(
            &mut a.paths[path]["get"],
            json!({"name":"Sec-WebSocket-Protocol","in":"header","required":true,"schema":{"const":protocol}}),
        );
    }

    let error = a.schema::<ApiError>();
    let paged_expired = json!({
        "description": "the cursor's pages expired or its authorization generation changed; start again without a cursor",
        "content": {"application/json": {"schema": error}}
    });
    for path in [
        "/snapshot",
        "/users",
        "/keys",
        "/devices",
        "/cameras",
        "/catalog",
        "/templates",
        "/storage",
        "/credentials",
        "/notification-rules",
        "/notification-channels",
        "/backup-places",
        "/mode/switches",
        "/cameras/{id}/talks",
    ] {
        a.paths[path]["get"]["responses"]["410"] = paged_expired.clone();
    }
    for (path, method, status, description) in [
        (
            "/backup",
            "put",
            "422",
            "invalid_value for an unknown class or camera",
        ),
        (
            "/backup-places/{id}",
            "put",
            "422",
            "invalid_value with the reason the name, the days, the folder or the store can't be used; a folder is looked at when it is new or changed, a store isn't asked anything",
        ),
        (
            "/backup-places/{id}/test",
            "post",
            "422",
            "invalid_value when a part of the store is missing or can't be one; what the store itself answers is in the 200 answer",
        ),
        (
            "/backup-key/confirm",
            "post",
            "404",
            "not_found when there is no key to confirm: none was made since the server started, or it was confirmed",
        ),
        (
            "/backup-key/confirm",
            "post",
            "422",
            "invalid_value with reason key_mistyped when these aren't the key's last eight letters",
        ),
        (
            "/backup-places/{id}/try",
            "post",
            "404",
            "not_found for an unknown place",
        ),
        (
            "/viewing",
            "put",
            "422",
            "invalid_value for an invalid camera text style or date or time pattern",
        ),
        (
            "/cameras/{id}",
            "put",
            "422",
            "invalid_value for an invalid camera setting, including a text overlay",
        ),
        (
            "/cameras/{id}/coverage",
            "get",
            "410",
            "the cursor points into a pruned range",
        ),
        (
            "/cameras/{id}/coverage",
            "get",
            "422",
            "invalid_value for an empty or reversed range",
        ),
        (
            "/cameras/{id}/export",
            "get",
            "422",
            "invalid_value for an empty or reversed range",
        ),
        (
            "/coverage",
            "get",
            "422",
            "invalid_value for an empty or reversed range, a resolution below its minimum, or too many cameras",
        ),
        (
            "/coverage",
            "get",
            "404",
            "not_found when any camera is unknown or concealed",
        ),
        (
            "/cameras/{id}/health",
            "get",
            "404",
            "not_found for a retired, unknown or concealed camera",
        ),
        (
            "/configuration",
            "put",
            "409",
            if OLDER_PATHS_REFUSE {
                "retired_id when the import would recreate a removed camera; use_remove_action when it leaves out a camera the server has; images_offline when it adds, moves or removes the images location; conflict when a new camera's ID equals, letter case aside, another camera's ID or footage folder; archive_unmapped while a camera has no archive mapping; removal_in_progress when it drops a footage location that still holds footage of a camera being removed. POST /config/import-preview lists them in this order"
            } else {
                "retired_id when the import would recreate a retired camera"
            },
        ),
        (
            "/trials",
            "post",
            "409",
            "conflict when a newer trial of the same thing from this device overtook it, or when four looks at video wait already",
        ),
        (
            "/trials",
            "post",
            "422",
            "invalid_value as saving the change would answer, for a day that isn't over, or with reason needs_video for a confidence lower than the saved one or than one in force that day, or for another model, which the stored tracks can't answer without video; with video, no_video when none was kept of the day and no_model without a detector model",
        ),
        (
            "/trials/{id}",
            "get",
            "410",
            "expired for a trial that is forgotten: a day old, replaced by a newer one, or from before the server's last start",
        ),
        (
            "/trials/{id}/events",
            "get",
            "410",
            "expired for a trial that is forgotten",
        ),
        (
            "/trials/{id}/pictures/{picture}",
            "get",
            "404",
            "not_found for an event that has none",
        ),
        (
            "/reruns",
            "post",
            "422",
            "invalid_value without a camera or for an empty time, with reason no_video when none is kept of those days",
        ),
        (
            "/reruns",
            "post",
            "409",
            "conflict when twenty go on or wait already",
        ),
        (
            "/reruns/{id}/paused",
            "put",
            "409",
            "conflict for one that has ended",
        ),
        (
            "/config/import-preview",
            "post",
            "409",
            "idempotency_mismatch when the Idempotency-Key was used for another request: another file, or the same file with another If-Match; blockers are listed in the 200 answer instead",
        ),
        (
            "/config/import-preview",
            "post",
            "412",
            "stale_version, with current_version, when If-Match is not the current configuration ETag",
        ),
        (
            "/config/import-preview",
            "post",
            "422",
            "invalid_value (or another 422) when the import's first refusal of the file would be that error, which the preview answers as the import would; a 422 met after a 409 is listed as a blocker instead",
        ),
        (
            "/config/import-preview",
            "post",
            "413",
            "too_large for a file over 2 MiB",
        ),
        (
            "/discoveries/{id}/add",
            "post",
            "409",
            "conflict until discovery completes successfully",
        ),
        (
            "/retention-previews",
            "post",
            "412",
            "stale_version, with current_version, when an item the change writes (for a copy, the source or a target) is not at the version given, as its write answers",
        ),
        (
            "/retention-previews",
            "post",
            "429",
            "rate_limited while the server keeps as many previews as it can, or while a request with the same Idempotency-Key is still being estimated past its wait",
        ),
        (
            "/retention-previews/{id}/apply",
            "post",
            "404",
            "not_found when the preview has expired (see expires_us) or the server has restarted since; estimate the change again. A replay of an apply that was answered still answers the same",
        ),
        (
            "/retention-previews/{id}/apply",
            "post",
            "409",
            "stale_preview when an item the change writes (for a copy, the source too) has changed since the preview, or the change would now alter the cameras' retention differently; new recordings and time passing do not make a preview stale",
        ),
        (
            "/video-plans/{id}/apply",
            "post",
            "422",
            "unsupported_feature for an unsupported target",
        ),
        (
            "/video-plans/{id}/save-own",
            "post",
            "409",
            "conflict when the target's own_save is not changed_since (nothing to review); stale_plan when the camera's management address or a stream address differs from the plan's preview (own_save becomes address_changed); superseded when a newer apply verified on the camera after this plan's target (own_save becomes superseded)",
        ),
        (
            "/video-plans/{id}/save-own",
            "post",
            "412",
            "stale_version, with current_version, when If-Match is not the camera's current version: read it and review again",
        ),
    ] {
        a.paths[path][method]["responses"][status] =
            json!({"description":description,"content":{"application/json":{"schema":error}}});
    }
    if OLDER_PATHS_REFUSE {
        // The legacy DELETE never succeeds on a camera: its refusal is the only answer it documents.
        let delete = &mut a.paths["/cameras/{id}"]["delete"];
        if let Some(responses) = delete["responses"].as_object_mut() {
            responses.retain(|status, _| !status.starts_with('2'));
        }
        delete["summary"] = json!("Refused: a camera is removed with POST /cameras/{id}/remove");
        delete["responses"]["409"] = json!({"description":"use_remove_action: a camera is removed with POST /cameras/{id}/remove; nothing changes","content":{"application/json":{"schema":error}}});
    }
    if CAMERA_STATE_ROUTES {
        for (path, method, status, description) in [
            (
                "/cameras",
                "get",
                "422",
                "invalid_value for an unknown state in the state filter",
            ),
            (
                "/catalog",
                "get",
                "422",
                "invalid_value for an unknown state in the state filter",
            ),
            (
                "/cameras/{id}/state",
                "put",
                "422",
                "invalid_value for an unknown state",
            ),
            (
                "/cameras/{id}/export",
                "get",
                "409",
                "camera_disabled while the camera is disabled, or when it was disabled after the export was authorized (even if enabled again since); nothing more of the file is sent",
            ),
        ] {
            a.paths[path][method]["responses"][status] =
                json!({"description":description,"content":{"application/json":{"schema":error}}});
        }
    }
    if CAMERA_REMOVAL_ROUTES {
        for (path, method, status, description) in [
            (
                "/cameras/{id}/removal",
                "get",
                "409",
                "archive_unmapped for a camera whose footage cannot be located",
            ),
            (
                "/cameras/{id}/remove",
                "post",
                "409",
                "archive_unmapped for a camera whose footage cannot be located",
            ),
            (
                "/cameras/{id}/remove",
                "post",
                "412",
                "stale_version for a changed or removed camera, unless the Idempotency-Key replays a committed removal",
            ),
            (
                "/storage/{id}",
                "delete",
                "409",
                "removal_in_progress while the location still holds footage of a camera being removed (the message names the camera), or is being checked or cannot be read while a removal is pending",
            ),
        ] {
            a.paths[path][method]["responses"][status] =
                json!({"description":description,"content":{"application/json":{"schema":error}}});
        }
    }
    if ANALYSIS_CONFIGURATION_ROUTES {
        for path in ["/zones", "/masks"] {
            a.paths[path]["get"]["responses"]["410"] = paged_expired.clone();
        }
        for (path, method, status, description) in [
            (
                "/zones",
                "get",
                "400",
                "malformed for a parameter that does not parse, or invalid_cursor for a cursor that does not decode or does not match the query",
            ),
            (
                "/zones",
                "get",
                "404",
                "not_found when camera_id is unknown, concealed, or retired to a live-only viewer",
            ),
            (
                "/zones",
                "get",
                "422",
                "invalid_value for a limit outside 1 to 200",
            ),
            ("/zones/{id}", "get", "400", "malformed for a non-UUID id"),
            (
                "/zones/{id}",
                "get",
                "404",
                "not_found for an unknown zone or a zone on a camera the caller may not see",
            ),
            (
                "/zones/{id}",
                "put",
                "400",
                "malformed for a non-UUID id, malformed precondition header, wrong content type, or a body that does not deserialise",
            ),
            (
                "/zones/{id}",
                "put",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/zones/{id}",
                "put",
                "412",
                "stale_version when If-Match does not match the current version or If-None-Match targets an existing zone",
            ),
            (
                "/zones/{id}",
                "put",
                "422",
                "invalid_value when a zone rule is broken (camera, name, polygon, classes, cap or camera change). With refusal_reasons.v1, `reason` names the check (api.md Refusal reasons), `field` the offending field (camera_id, name, polygon or classes; null for the cap) and `message` says what is wrong for a person",
            ),
            (
                "/zones/{id}",
                "put",
                "428",
                "precondition_required when neither If-Match nor If-None-Match is sent",
            ),
            (
                "/zones/{id}",
                "delete",
                "400",
                "malformed for a non-UUID id, malformed If-Match header, or If-None-Match on delete",
            ),
            (
                "/zones/{id}",
                "delete",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/zones/{id}",
                "delete",
                "412",
                "stale_version when If-Match does not match the current version or the zone does not exist",
            ),
            (
                "/zones/{id}",
                "delete",
                "428",
                "precondition_required when If-Match is absent",
            ),
            (
                "/masks",
                "get",
                "400",
                "malformed for a parameter that does not parse, or invalid_cursor for a cursor that does not decode or does not match the query",
            ),
            (
                "/masks",
                "get",
                "404",
                "not_found when camera_id is unknown, concealed, or retired to a live-only viewer",
            ),
            (
                "/masks",
                "get",
                "422",
                "invalid_value for a limit outside 1 to 200",
            ),
            ("/masks/{id}", "get", "400", "malformed for a non-UUID id"),
            (
                "/masks/{id}",
                "get",
                "404",
                "not_found for an unknown mask or a mask on a camera the caller may not see",
            ),
            (
                "/masks/{id}",
                "put",
                "400",
                "malformed for a non-UUID id, malformed precondition header, wrong content type, or a body that does not deserialise",
            ),
            (
                "/masks/{id}",
                "put",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/masks/{id}",
                "put",
                "412",
                "stale_version when If-Match does not match the current version or If-None-Match targets an existing mask",
            ),
            (
                "/masks/{id}",
                "put",
                "422",
                "invalid_value when a mask rule is broken (camera, name, polygon, cap or camera change). With refusal_reasons.v1, `reason` names the check (api.md Refusal reasons), `field` the offending field (camera_id, name or polygon; null for the cap) and `message` says what is wrong for a person",
            ),
            (
                "/masks/{id}",
                "put",
                "428",
                "precondition_required when neither If-Match nor If-None-Match is sent",
            ),
            (
                "/masks/{id}",
                "delete",
                "400",
                "malformed for a non-UUID id, malformed If-Match header, or If-None-Match on delete",
            ),
            (
                "/masks/{id}",
                "delete",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/masks/{id}",
                "delete",
                "412",
                "stale_version when If-Match does not match the current version or the mask does not exist",
            ),
            (
                "/masks/{id}",
                "delete",
                "428",
                "precondition_required when If-Match is absent",
            ),
            (
                "/analysis",
                "get",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/analysis",
                "put",
                "400",
                "malformed for a malformed precondition header, wrong content type, a body that does not deserialise, a fields value other than a comma-separated list of preview, record_classes, timed_stills and search, with fields=preview a body without preview_max_bytes or the defaults' preview_every_us, with fields=record_classes a body without the defaults' record_classes, or with fields=search a body without search.enabled",
            ),
            (
                "/analysis",
                "put",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/analysis",
                "put",
                "412",
                "stale_version when If-Match does not match the current version or If-None-Match: * is sent (the resource always exists)",
            ),
            (
                "/analysis",
                "put",
                "422",
                "invalid_value when an analysis rule is broken (uninstalled detector model on change, invalid default, unknown key in detector or defaults, or preview_max_bytes under 1,000,000,000), with field null",
            ),
            (
                "/analysis",
                "put",
                "428",
                "precondition_required when If-Match is absent",
            ),
            (
                "/cameras/{id}/analysis",
                "get",
                "400",
                "malformed for a non-UUID id",
            ),
            (
                "/cameras/{id}/analysis",
                "get",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/cameras/{id}/analysis",
                "get",
                "404",
                "not_found for an unknown or retired camera",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "400",
                "malformed for a non-UUID id, malformed precondition header, wrong content type, a body that does not deserialise, or a fields value other than a comma-separated list of preview and record_classes",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "404",
                "not_found for an unknown or retired camera",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "412",
                "stale_version when If-Match does not match the current version or If-None-Match: * is sent (the resource always exists)",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "422",
                "invalid_value when an override key is unknown or its value is null or invalid, with field null",
            ),
            (
                "/cameras/{id}/analysis",
                "put",
                "428",
                "precondition_required when If-Match is absent",
            ),
            (
                "/cameras/{id}/analysis/effective",
                "get",
                "400",
                "malformed for a non-UUID id",
            ),
            (
                "/cameras/{id}/analysis/effective",
                "get",
                "403",
                "forbidden for a non-admin caller",
            ),
            (
                "/cameras/{id}/analysis/effective",
                "get",
                "404",
                "not_found for an unknown or retired camera",
            ),
        ] {
            a.paths[path][method]["responses"][status] =
                json!({"description":description,"content":{"application/json":{"schema":error}}});
        }
    }
    if ANALYSIS_READ_ROUTES {
        for (path, method, status, description) in [
            (
                "/incidents",
                "get",
                "400",
                "malformed for a parameter that does not parse or an area without exactly one camera, or invalid_cursor for a cursor that does not decode",
            ),
            (
                "/incidents",
                "get",
                "404",
                "not_found when any camera in cameras is unknown or concealed",
            ),
            (
                "/incidents",
                "get",
                "422",
                "invalid_value for a class code outside valid_class_code, a range with end_us <= start_us, a limit outside 1 to 500, or, with a reason, an area that is no outline a zone could have",
            ),
            (
                "/incidents/search",
                "get",
                "400",
                "malformed for both or neither of q and similar_to, a q of no or more than 200 characters, an area without exactly one camera, or a parameter that does not parse; invalid_cursor for a cursor that does not decode, or that is another caller's or another search's",
            ),
            (
                "/incidents/search",
                "get",
                "404",
                "not_found when any camera in cameras is unknown or concealed, or the incident in similar_to is unknown or on a camera the caller may not play back",
            ),
            (
                "/incidents/search",
                "get",
                "409",
                "not_searchable when the incident in similar_to has no picture, or its picture has not been gone through yet",
            ),
            (
                "/incidents/search",
                "get",
                "410",
                "expired for the cursor of a search the server no longer keeps: search again",
            ),
            (
                "/incidents/search",
                "get",
                "422",
                "invalid_value for a class code outside valid_class_code, a range with end_us <= start_us, a limit outside 1 to 200, or, with a reason, an area that is no outline a zone could have",
            ),
            (
                "/incidents/search",
                "get",
                "503",
                "search_unavailable while search is off or has no model to search with; unavailable while analysis is, or when too many searches wait",
            ),
            (
                "/movement",
                "get",
                "400",
                "malformed for a parameter that is missing or does not parse, or invalid_cursor for a cursor that does not decode",
            ),
            (
                "/movement",
                "get",
                "404",
                "not_found when the camera is unknown or concealed",
            ),
            (
                "/movement",
                "get",
                "422",
                "invalid_value for a range with end_us <= start_us, a limit outside 1 to 500, or, with a reason, an area that is no outline a zone could have",
            ),
            (
                "/incidents/{id}",
                "get",
                "400",
                "malformed for a non-UUID id",
            ),
            (
                "/incidents/{id}",
                "get",
                "404",
                "not_found for an unknown incident or a camera the caller may not see",
            ),
            (
                "/tracks/{id}",
                "get",
                "400",
                "malformed for a non-UUID id or a parameter that does not parse",
            ),
            (
                "/tracks/{id}",
                "get",
                "404",
                "not_found for an unknown track or a camera the caller may not see",
            ),
            (
                "/cameras/{id}/tracks",
                "get",
                "400",
                "malformed for a non-UUID id or a parameter that does not parse",
            ),
            (
                "/cameras/{id}/tracks",
                "get",
                "404",
                "not_found for an unknown or concealed camera",
            ),
            (
                "/cameras/{id}/tracks",
                "get",
                "422",
                "invalid_value for a range with end_us <= start_us or longer than one hour",
            ),
            (
                "/activity",
                "get",
                "400",
                "malformed for a parameter that does not parse, or an area without exactly one camera",
            ),
            (
                "/activity",
                "get",
                "404",
                "not_found when any camera in cameras is unknown or concealed",
            ),
            (
                "/activity",
                "get",
                "422",
                "invalid_value for a class code outside valid_class_code, a range with end_us <= start_us, resolution_us below 60,000,000, more than 2,000 buckets, or, with a reason, an area that is no outline a zone could have",
            ),
            (
                "/activity/days",
                "get",
                "400",
                "malformed for a parameter that does not parse, or an area without exactly one camera",
            ),
            (
                "/activity/days",
                "get",
                "404",
                "not_found when any camera in cameras is unknown or concealed",
            ),
            (
                "/activity/days",
                "get",
                "422",
                "invalid_value for a class code outside valid_class_code, from after to, a range over 62 days, an unknown tz, or, with a reason, an area that is no outline a zone could have",
            ),
        ] {
            a.paths[path][method]["responses"][status] =
                json!({"description":description,"content":{"application/json":{"schema":error}}});
        }
    }
    if ANALYSIS_IMAGE_ROUTES {
        for (path, method, status, description) in [
            (
                "/snapshots/{id}",
                "get",
                "400",
                "malformed for a non-UUID id, a width parameter that does not parse or is too large to parse, or a crop other than subject",
            ),
            (
                "/snapshots/{id}",
                "get",
                "404",
                "not_found for an unknown snapshot, missing stored bytes, a camera the caller may not see, or crop=subject on a snapshot without a subject crop",
            ),
            (
                "/snapshots/{id}",
                "get",
                "422",
                "invalid_value for width equal to 0",
            ),
            (
                "/cameras/{id}/picture",
                "get",
                "400",
                "malformed for a non-UUID id or a parameter that does not parse or is too large to parse",
            ),
            (
                "/cameras/{id}/picture",
                "get",
                "404",
                "not_found for an unknown or concealed camera, or when no preview picture is stored within tolerance",
            ),
            (
                "/cameras/{id}/picture",
                "get",
                "422",
                "invalid_value for width equal to 0 or tolerance_us above 300,000,000",
            ),
            (
                "/cameras/{id}/pictures",
                "get",
                "400",
                "malformed for a non-UUID id or a parameter that does not parse or is too large to parse",
            ),
            (
                "/cameras/{id}/pictures",
                "get",
                "404",
                "not_found for an unknown or concealed camera",
            ),
            (
                "/cameras/{id}/pictures",
                "get",
                "422",
                "invalid_value for a range with end_us <= start_us or a limit outside 1 to 500",
            ),
            (
                "/cameras/{id}/stills",
                "get",
                "400",
                "malformed for a non-UUID id or an authorized request with invalid query parameters, or invalid_cursor for a tampered or mismatched cursor",
            ),
            (
                "/cameras/{id}/stills",
                "get",
                "404",
                "not_found for an unknown or concealed camera without the playback grant (including when query parameters are malformed)",
            ),
            (
                "/cameras/{id}/stills",
                "get",
                "410",
                "expired when a pagination cursor has expired or its grant has changed",
            ),
            (
                "/cameras/{id}/stills",
                "get",
                "422",
                "invalid_value when to <= from or limit is outside 1 to 500",
            ),
            (
                "/cameras/{id}/stills/nearest",
                "get",
                "400",
                "malformed for a non-UUID id or an authorized request with an invalid t query parameter",
            ),
            (
                "/cameras/{id}/stills/nearest",
                "get",
                "404",
                "not_found for an unknown or concealed camera without the playback grant (including when t is malformed), or when no timed still is stored within one cadence step of t",
            ),
            (
                "/cameras/{id}/stills/nearest",
                "get",
                "503",
                "unavailable when the images storage location is away",
            ),
            (
                "/cameras/{id}/stills/{time_us}",
                "get",
                "400",
                "malformed for a non-UUID id or an authorized request with a malformed time_us path parameter",
            ),
            (
                "/cameras/{id}/stills/{time_us}",
                "get",
                "404",
                "not_found for an unknown or concealed camera without the playback grant (including when time_us is malformed), or when no timed still is stored at time_us",
            ),
            (
                "/cameras/{id}/stills/{time_us}",
                "get",
                "503",
                "unavailable when the images storage location is away",
            ),
        ] {
            a.paths[path][method]["responses"][status] =
                json!({"description":description,"content":{"application/json":{"schema":error}}});
        }
    }
    for (path, method, status, description) in [
        (
            "/notification-rules/{id}",
            "put",
            "422",
            "invalid_value when a rule breaks a rule of the contract: name, an unknown channel, camera or zone, a class code, a kind, the schedule, the cooldown, a repeat in a list, or the cap of 100 rules",
        ),
        (
            "/notification-channels/{id}",
            "put",
            "422",
            "invalid_value for a bad name or setting, settings missing on create or on a type change, a setting of the other type, or the cap of 32 channels",
        ),
        (
            "/notification-channels/{id}",
            "delete",
            "409",
            "in_use while a rule sends to the channel",
        ),
        (
            "/notification-channels/{id}/test",
            "post",
            "404",
            "not_found for an unknown channel",
        ),
        (
            "/notification-channels/{id}/test",
            "post",
            "503",
            "unavailable while the server's notification delivery is not running",
        ),
        (
            "/apple-push/pictures/{id}",
            "get",
            "404",
            "not_found for every refusal: an unknown delivery, a wrong or expired ticket, a registration or grant that is gone, or a picture that is not stored",
        ),
        (
            "/notification-deliveries",
            "get",
            "422",
            "invalid_value for a limit outside 1 to 500",
        ),
    ] {
        a.paths[path][method]["responses"][status] =
            json!({"description":description,"content":{"application/json":{"schema":error}}});
    }
    // Every path/operation was built as a JSON object above.
    for (path, methods) in a.paths.as_object_mut().expect("path inventory") {
        for (method, op) in methods.as_object_mut().expect("operation inventory") {
            op["responses"]["429"] = json!({"$ref":"#/components/responses/RateLimited"});
            for (status, response) in op["responses"]
                .as_object_mut()
                .expect("operation responses")
            {
                if !status.starts_with('2') {
                    continue;
                }
                // A device's tunnel keys have no version: whoever sends them replaces them.
                if method == "put" && status != "204" && path != "/connection/peer" {
                    response["headers"]["X-Resource-Version"] = json!({"required":true,"description":"Current version, usable for the next conditional edit","schema":{"$ref":"#/components/schemas/Version"}});
                    response["headers"]["ETag"] = json!({"description":"Only when the request representation was saved byte-for-byte","schema":{"type":"string"}});
                }
                if [
                    "/info",
                    "/credentials",
                    "/pairings",
                    "/sign-in",
                    "/visits",
                    "/password/",
                    "/users",
                    "/server-settings/account-email",
                    "/devices",
                    "/keys",
                    "/session",
                    "/logout",
                    "/configuration",
                    "/config/",
                    "/notification-channels",
                ]
                .iter()
                .any(|prefix| path.starts_with(prefix))
                {
                    response["headers"]["Cache-Control"] =
                        json!({"required":true,"schema":{"const":"no-store"}});
                }
            }
        }
    }
    let mut definitions = json!(a.schemas.definitions());
    if CAMERA_STATE_ROUTES {
        // A camera PUT may give `state` without `enabled`: the server derives one from the other, and when both are
        // given they must agree.
        let put = &mut definitions["PutCamera"];
        if let Some(required) = put["required"].as_array_mut() {
            required.retain(|field| field != "enabled");
        }
        // One of the two is needed (a request with neither is 400 malformed), and `state`, when given, is a state:
        // never null.
        put["anyOf"] = json!([{"required":["state"]},{"required":["enabled"]}]);
        let description = put["properties"]["state"]["description"].clone();
        put["properties"]["state"] =
            json!({"$ref":"#/components/schemas/CameraState","description":description});
    }
    json_constraints(&mut definitions);
    json!({"openapi":"3.1.0","info":{"title":"Spywake API","version":"0"},"servers":[{"url":"/v0"}],"paths":a.paths,
        "security":[{"bearer":[]},{"session":[]}],"components":{"responses":{"RateLimited":{"description":"Throttled","headers":{"Retry-After":{"required":true,"schema":{"type":"integer","minimum":1}}},"content":{"application/json":{"schema":error}}}},"schemas":definitions,"securitySchemes":{
        "bearer":{"type":"http","scheme":"bearer"},"session":{"type":"apiKey","in":"cookie","name":"__Host-sw_session"},
        "notification_picture":{"type":"apiKey","in":"header","name":"Authorization","description":"Spywake-Picture followed by a space and the ticket"}}}})
}

fn json_constraints(defs: &mut Value) {
    // Serde maps every unknown tag to Resource::Unknown. Keep known tags out
    // of the fallback so malformed known payloads still fail schema validation.
    let branches = defs["Resource"]["oneOf"]
        .as_array_mut()
        .expect("derived tagged enum");
    branches.retain(|branch| branch["properties"]["kind"]["enum"] != json!(["unknown"]));
    let known: Vec<_> = branches
        .iter()
        .map(|b| b["properties"]["kind"]["enum"][0].clone())
        .collect();
    branches.push(json!({"type":"object","required":["kind"],"properties":{"kind":{"type":"string","not":{"enum":known}},"data":true}}));
    defs["Version"]["minimum"] = json!(1);
    defs["Version"]["maximum"] = json!(MAX_EXACT);
    defs["PageQuery"]["properties"]["limit"]["default"] = json!(50);
    if let Some(limit) = defs
        .pointer_mut("/CameraItemsQuery/properties/limit")
        .and_then(Value::as_object_mut)
    {
        limit.insert("default".into(), json!(50));
    }
    if let Some(limit) = defs
        .pointer_mut("/CameraListQuery/properties/limit")
        .and_then(Value::as_object_mut)
    {
        limit.insert("default".into(), json!(50));
    }
    defs["ServerLimits"]["properties"]["playback_credit_max"]["minimum"] = json!(32);
    defs["ServerLimits"]["properties"]["playback_credit_max"]["maximum"] = json!(256);
    defs["ServerLimits"]["properties"]["playback_max_duration_us"]["minimum"] = json!(1);
    defs["ServerLimits"]["properties"]["playback_max_duration_us"]["maximum"] =
        json!(sw_api::PLAYBACK_MAX_DURATION_US);
    defs["PutBackup"]["properties"]["schema_version"]["enum"] = json!([0, 1, 2]);
    defs["SpkiSha256"]["pattern"] = json!("^[A-Za-z0-9+/]{42}[AEIMQUYcgkosw048]=$");
    defs["Info"]["properties"]["next_spki_sha256"]["uniqueItems"] = json!(true);
    for field in ["width", "height"] {
        defs["OsdRect"]["properties"][field]["exclusiveMinimum"] = json!(0);
    }
    defs["Id"]["format"] = json!("uuid");
    defs["Id"]["pattern"] = json!("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$");
    for (name, min) in [
        ("Uint", 0),
        ("TimeUs", -MAX_EXACT),
        ("ClockOffset", -MAX_EXACT),
    ] {
        defs[name]["minimum"] = json!(min);
        defs[name]["maximum"] = json!(MAX_EXACT);
    }
    defs["Subscriptions"]["properties"]["lanes"]["maxItems"] = json!(32);
    defs["Lane"]["properties"]["lane"]["minimum"] = json!(1);
    defs["Lane"]["properties"]["lane"]["maximum"] = json!(u16::MAX);
    defs["PutCredential"]["properties"]["password"]["writeOnly"] = json!(true);
    defs["RegisterApplePush"]["properties"]["token"]["writeOnly"] = json!(true);
    defs["PutNotificationChannel"]["properties"]["settings"]["writeOnly"] = json!(true);
    for field in [
        "url",
        "headers",
        "signing_secret",
        "server",
        "topic",
        "token",
        "application_token",
        "user_key",
        "device",
        "priority",
    ] {
        defs["ChannelSettings"]["properties"][field]["writeOnly"] = json!(true);
    }
    for method in defs["EmailSettings"]["oneOf"]
        .as_array_mut()
        .expect("derived tagged enum")
    {
        for field in ["app_password", "api_key"] {
            if let Some(schema) = method["properties"].get_mut(field) {
                schema["writeOnly"] = json!(true);
            }
        }
    }
    defs["MqttSettings"]["properties"]["password"]["writeOnly"] = json!(true);
    for name in ["MqttSettings", "MqttView"] {
        defs[name]["properties"]["port"]["minimum"] = json!(1);
    }
    defs["NotificationRule"]["properties"]["channel_ids"]["uniqueItems"] = json!(true);
    defs["NotificationRule"]["properties"]["cooldown_us"]["maximum"] = json!(MAX_COOLDOWN_US);
    if let Some(limit) = defs
        .pointer_mut("/DeliveriesQuery/properties/limit")
        .and_then(Value::as_object_mut)
    {
        limit.insert("default".into(), json!(50));
    }
    defs["Backup"]["properties"]["schema_version"]["enum"] = json!([0, 1, 2]);
    // OpenAPI 3.1 uses JSON Schema 2020-12: tuple schemas use prefixItems rather than array-valued items.
    for name in ["TrackSample", "CameraTrackSample"] {
        if let Some(tuple) = defs[name].as_object_mut().and_then(|o| o.remove("items")) {
            defs[name]["prefixItems"] = tuple;
        }
    }
}
