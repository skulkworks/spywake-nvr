# Alerts over MQTT, and Home Assistant

Settings → Notifications → Send to → Add… → MQTT sends alerts to an MQTT broker. A rule sends to it like to any other place. Send Test sends one message without a picture.

## What is sent

For each alert, one JSON message goes to the topic you choose (`cameras/alerts` unless you change it). If the event has a picture, that goes to the picture topic just before it, as a plain PNG file 320 pixels wide. So whatever reacts to the JSON finds the right picture already there. Leave the picture topic empty to send none.

```json
{
  "id": "f357487e-8c7e-429a-a60e-82e87c57a561-start",
  "time_us": 1798422351594484,
  "title": "person on Driveway",
  "body": "Zones: Gate",
  "link": "https://your-server:8766/events?incident=f357487e-8c7e-429a-a60e-82e87c57a561",
  "priority": "normal",
  "tags": ["person"],
  "image": { "media_type": "image/png", "width": 320, "height": 180 },
  "event": {
    "incident_id": "f357487e-8c7e-429a-a60e-82e87c57a561",
    "phase": "start",
    "kind": "object",
    "camera_id": "0c1f1d3e-5d0a-4c55-9d0b-0d6f2f1f5a11",
    "camera_name": "Driveway",
    "classes": [1],
    "class_names": ["person"],
    "zone_ids": ["5b7b8f0a-2a0c-4a51-8f3e-3f0f5a6f7b22"],
    "zone_names": ["Gate"],
    "start_us": 1798422349594484,
    "activity_start_us": 1798422351594484,
    "end_us": null
  }
}
```

- `event.phase` is `start`, or `end` when the rule also notifies at the end. The end has the same `incident_id`, an `end_us`, and a title that ends in "ended".
- Times ending in `_us` are microseconds since 1970, UTC. In a Home Assistant template: `{{ (value_json.time_us / 1000000) | as_datetime | as_local }}`.
- Send Test's `event` is only `{"test": true}`.
- If the broker is away, an alert is tried again for about five minutes. A message can arrive twice after a restart of the server; it has the same `id`.
- The broker is never asked to keep the JSON message, because Home Assistant would run its automations again for an old alert each time it reconnects. "Keep the last picture" does it for the picture only.

## The broker and its login

Home Assistant's own broker, the Mosquitto app, always asks for a login and has no certificate until you give it one. So the usual settings are port 1883 with encryption off. Without encryption, the password is only sent to an address in your home network, or in a private network such as Tailscale.

With encryption on (usually port 8883), the server's computer has to trust the broker's certificate, and the certificate has to be for the name you enter. A certificate from Let's Encrypt works. For one you made yourself, add its authority to the System keychain on the server's Mac and trust it there.

A "Delivered" message is one the broker took. If the broker has rules about who may write to which topic, it can take a message and then drop it without saying so.

## Home Assistant, step by step

1. In Home Assistant, install the Mosquitto broker app and the MQTT integration if you don't have them. Add a user for the cameras under Settings → People → Users.
2. Here, add a place to send to: MQTT, your Home Assistant's address (such as `homeassistant.local`), port 1883, encryption off, and that user's name and password. Turn on Keep the last picture. Press Send Test: it should say it arrived.
3. Choose it in a rule. For the sensor below, also turn on the notification at the end of the event.
4. Add this to Home Assistant's `configuration.yaml` and restart it:

```yaml
mqtt:
  - image:
      name: "Last camera alert"
      unique_id: last_camera_alert
      image_topic: "cameras/alerts/picture"
      content_type: "image/png"
  - binary_sensor:
      name: "Camera event"
      unique_id: camera_event
      state_topic: "cameras/alerts"
      value_template: "{{ {'start': 'ON', 'end': 'OFF'}.get(value_json.event.phase, '') }}"
      device_class: motion
```

`image.last_camera_alert` is the last picture, for a dashboard. `binary_sensor.camera_event` is on during an event. With several events at once, it goes off when the first of them ends.

5. Make an automation (Settings → Automations & scenes → Create automation → ⋮ → Edit in YAML), with your phone's own notify action:

```yaml
alias: "Camera alert on my phone"
triggers:
  - trigger: mqtt
    topic: "cameras/alerts"
conditions:
  - condition: template
    value_template: "{{ trigger.payload_json.event.phase | default('test') != 'end' }}"
actions:
  - action: notify.mobile_app_your_phone
    data:
      message: "{{ trigger.payload_json.title }}"
      data:
        image: "/api/image_proxy/image.last_camera_alert"
        url: "{{ trigger.payload_json.link or '/' }}"
        clickAction: "{{ trigger.payload_json.link or '/' }}"
mode: queued
```

Send Test runs this automation too. For one camera only, add the condition `{{ trigger.payload_json.event.camera_name | default('') == 'Driveway' }}`. For a separate picture for each camera, add one place to send to and one rule for each, with topics of their own.

The keys are from Home Assistant's pages on [MQTT image](https://www.home-assistant.io/integrations/image.mqtt/), [MQTT binary sensor](https://www.home-assistant.io/integrations/binary_sensor.mqtt/), the [MQTT trigger](https://www.home-assistant.io/triggers/mqtt/) and its [data](https://www.home-assistant.io/docs/automation/trigger-data/#mqtt-triggers), and [pictures in phone notifications](https://companion.home-assistant.io/docs/notifications/notification-attachments/), which take JPEG, PNG and GIF. That is why the picture is a PNG and not the WebP the server keeps. The example was loaded into Home Assistant 2026.12 with a Mosquitto broker on 28 December 2026: the picture, the sensor and the automation worked, and the kept picture was there again after a restart. The notification on a phone was not tried.

## Appearing in Home Assistant by itself

This isn't built. Home Assistant can add devices it finds on the broker ([MQTT discovery](https://www.home-assistant.io/integrations/mqtt/#mqtt-discovery)), and then steps 4 and the topics would not be needed. It would take:

- One message for each camera, kept by the broker, on `homeassistant/device/<id>/config`, that describes its device: a picture, a motion sensor, and perhaps one sensor each for people, vehicles and animals. Home Assistant asks for a unique ID for each, and for the name of the software that made them.
- Topics for each camera, and a plain ON or OFF beside the JSON, counted over the camera's open events so it only goes off when the last one ends.
- Sending all this again when a camera is added, renamed or removed, and an empty message when one goes away or the place to send to is deleted.
- A connection that stays open. Today each alert makes its own and closes it. An open one lets Home Assistant see when the server is gone, and lets the server hear Home Assistant start and introduce itself again. The same connection could later take a command, such as switching to Away.
- Events for every camera, not only the ones a rule picks. So it would be a switch of its own rather than a place a rule sends to.
