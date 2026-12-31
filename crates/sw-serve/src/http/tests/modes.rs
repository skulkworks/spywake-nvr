//! `/mode` over HTTP: advertised, read by everybody signed in, switched by administrators and whoever they allow, and its
//! list for administrators alone.
use super::viewing::viewer_device;
use super::*;

#[tokio::test]
async fn the_mode_is_everybodys_to_read_and_an_administrators_to_switch() {
    let h = Harness::new().await;
    let kim = viewer_device(&h, vec![]).await;
    let get = async |path, who: &str| h.send(Method::GET, path, Some(who), &[], None).await;
    let info = get("/v0/info", &kim).await;
    let capabilities = info.body["capabilities"].as_array().unwrap();
    assert!(capabilities.contains(&json!("modes.v1")));
    let read = get("/v0/mode", &kim).await;
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(
        (
            &read.body["value"]["mode"],
            &read.body["value"]["can_switch"]
        ),
        (&json!("away"), &json!(false))
    );
    let away = json!({"mode": "away"});
    let refused = h
        .send(Method::PUT, "/v0/mode", Some(&kim), &[], Some(&away))
        .await;
    assert_eq!(refused.status, 403);
    // No precondition: the last one to press wins.
    let home = json!({"mode": "home"});
    assert_eq!(h.admin_put("/v0/mode", &[], &home).await.status, 200);
    let put = h.admin_put("/v0/mode", &[], &away).await;
    assert_eq!(put.status, 200, "{}", put.body);
    let value = &put.body["value"];
    let (at, from) = (value["at_us"].as_i64(), value["from_us"].as_i64());
    assert_eq!(from.unwrap() - at.unwrap(), sw_api::AWAY_WAIT_US);
    assert_eq!(
        h.admin_put("/v0/mode", &[], &json!({"mode": "night"}))
            .await
            .status,
        400
    );
    assert_eq!(get("/v0/mode/switches", &kim).await.status, 403);
    let list = get("/v0/mode/switches", &h.admin_token).await;
    assert_eq!(list.body["items"][0]["mode"], "away", "{}", list.body);
}
