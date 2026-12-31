"""Loopback-only camera fixture. Start with --help; stdout contains only its assigned ports."""

import argparse
import base64
import datetime
import hashlib
import hmac
import http.server
import json
import os
import re
import secrets
import socket
import threading
import time
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET
from xml.sax.saxutils import escape
from stream import SPEAKERS, Rtsp, Server, auth_scheme

TT = "http://www.onvif.org/ver10/schema"
MEDIA = "http://www.onvif.org/ver10/media/wsdl"
DEVICE = "http://www.onvif.org/ver10/device/wsdl"
EVENTS = "http://www.onvif.org/ver10/events/wsdl"
WSNT = "http://docs.oasis-open.org/wsn/b-2"
WSTOP = "http://docs.oasis-open.org/wsn/t-1"
WSA = "http://www.w3.org/2005/08/addressing"
TNS1 = "http://www.onvif.org/ver10/topics"

DEFAULT_EVENT_TOPICS = [
    "tns1:RuleEngine/CellMotionDetector/Motion",
    "tns1:VideoSource/MotionAlarm",
    "tns1:RuleEngine/LineDetector/Crossed",
    "tns1:RuleEngine/FieldDetector/ObjectsInside",
]


def parse_iso_duration(raw, default=10.0):
    if not raw:
        return default
    m = re.fullmatch(
        r"PT(?:(\d+(?:\.\d+)?)H)?(?:(\d+(?:\.\d+)?)M)?(?:(\d+(?:\.\d+)?)S)?",
        raw.strip(),
    )
    if not m or not any(m.groups()):
        return default
    hours = float(m.group(1) or 0.0)
    minutes = float(m.group(2) or 0.0)
    seconds = float(m.group(3) or 0.0)
    return max(0.05, hours * 3600.0 + minutes * 60.0 + seconds)


def iso_utc(dt):
    return dt.astimezone(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def build_topic_set_xml(topics):
    tree = {}
    prefixes = set()
    for raw in topics:
        parts = [p for p in raw.strip().split("/") if p]
        if not parts:
            continue
        node = tree
        for idx, part in enumerate(parts):
            if ":" in part:
                prefix, _ = part.split(":", 1)
                prefixes.add(prefix)
            if part not in node:
                node[part] = {"_topic": False, "_children": {}}
            if idx == len(parts) - 1:
                node[part]["_topic"] = True
            node = node[part]["_children"]

    def render(children):
        out = []
        for name, info in children.items():
            attr = ' wstop:topic="true"' if info["_topic"] else ""
            inner = render(info["_children"])
            if inner:
                out.append(f"<{name}{attr}>{inner}</{name}>")
            else:
                out.append(f"<{name}{attr}/>")
        return "".join(out)

    extra_ns = "".join(
        f' xmlns:{p}="http://example.invalid/topics/{escape(p)}"'
        for p in sorted(prefixes)
        if p != "tns1"
    )
    return f'<wstop:TopicSet xmlns:wstop="{WSTOP}" xmlns:tns1="{TNS1}"{extra_ns}>{render(tree)}</wstop:TopicSet>'


class PullSubscription:
    def __init__(self, sub_id, lock, termination_s, timeline):
        self.sub_id = sub_id
        self.cond = threading.Condition(lock)
        self.termination_s = termination_s
        self.created_mono = time.monotonic()
        self.expires_mono = self.created_mono + termination_s
        self.timeline = sorted(timeline, key=lambda ev: float(ev.get("at_ms", 0)))
        self.next_index = 0
        self.closed = False


def tag(e):
    return e.tag.split("}")[-1]


def text(e, name):
    return next((v.text for v in e.iter() if tag(v) == name), None)


def md5(s):
    return hashlib.md5(s.encode()).hexdigest()


class Camera:
    host = "127.0.0.1"
    maker = "Fixture"
    model = "Synthetic"
    h264_profile = "Baseline"

    def __init__(self, args):
        self.args = args
        self.user = os.environ.get("FAKECAM_USERNAME", "fixture")
        self.password = os.environ.get("FAKECAM_PASSWORD", "fixture-secret")
        self.nonce = secrets.token_hex(24)
        self.epr = "urn:uuid:" + str(uuid.uuid4())
        self.failed = 0
        self.lock = threading.RLock()
        self.viewers = []
        self.stopped = False
        self.writes = 0
        self.widget_reads = 0
        self.sub_seq = 0
        self.pull_ok_count = 0
        self.stale_once_sent = set()
        self.create_503_sent = 0
        self.subscriptions = {}
        self.event_timeline = []
        if args.events_file:
            with open(args.events_file, "r", encoding="utf-8") as fh:
                self.event_timeline = json.load(fh)
        elif args.events_json:
            self.event_timeline = json.loads(args.events_json)
        if args.events_topics is not None:
            self.event_topics = [
                t.strip() for t in args.events_topics.split(",") if t.strip()
            ]
        else:
            seen = list(DEFAULT_EVENT_TOPICS)
            for ev in self.event_timeline:
                topic = ev.get("topic")
                if topic and topic not in seen:
                    seen.append(topic)
            self.event_topics = seen
        self.tables = {
            "NTP": {"NTP.Address": "time.example", "NTP.Enable": "false"},
            "VideoWidget": {},
            "Encode": {},
        }
        # What real cameras answer: a model without a speaker answers 400 for its volume.
        if args.sound or args.speaker_volume:
            self.tables["AudioInputVolume"] = {"AudioInputVolume[0]": "100"}
            self.tables["AudioInDenoise"] = {
                "AudioInDenoise[0].enable": "true",
                "AudioInDenoise[0].level": "50",
            }
        if args.speaker_volume:
            self.tables["AudioOutputVolume"] = {"AudioOutputVolume[0]": "100"}
        for item, rect in [
            ("TimeTitle", [5300, 160, 8000, 800]),
            ("ChannelTitle", [100, 200, 1024, 890]),
        ]:
            if args.clock_only and item == "ChannelTitle":
                continue
            prefix = f"VideoWidget[0].{item}."
            self.tables["VideoWidget"][prefix + "EncodeBlend"] = (
                "unknown" if args.malformed_title and item == "ChannelTitle" else "1"
            )
            self.tables["VideoWidget"].update(
                {f"{prefix}Rect[{i}]": str(v) for i, v in enumerate(rect)}
            )
        main_w, main_h = (int(n) for n in args.main_size.split("x"))
        for i, (w, h, codec, fps, gop) in enumerate(
            [
                (main_w, main_h, args.main_codec, args.main_fps, args.main_gop),
                (320, 240, "H264", 10, 5),
            ]
        ):
            values = dict(
                Width=w,
                Height=h,
                Compression=codec,
                FPS=fps,
                GOP=gop,
                BitRate=1024,
                BitRateControl="VBR",
                SmartCodec="false",
                Quality=4,
                QualityRange=6,
            )
            self.tables["Encode"].update(
                {self.prefix(i) + k: str(v) for k, v in values.items()}
            )

    @staticmethod
    def slot(i):
        if i not in (0, 1):
            raise ValueError()
        return "MainFormat[0]" if i == 0 else "ExtraFormat[0]"

    def prefix(self, i):
        if self.args.second_channel and i == 1:
            return "Encode[1].MainFormat[0].Video."
        return "Encode[0]." + self.slot(i) + ".Video."

    def video(self, i):
        p = self.prefix(i)
        with self.lock:
            return {
                k[len(p) :]: v
                for k, v in self.tables["Encode"].items()
                if k.startswith(p)
            }

    def audit(self, event):
        path = os.environ.get("FAKECAM_AUDIT")
        if path:
            with open(path, "a", encoding="ascii") as out:
                print(event, file=out)

    def utc(self):
        return datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(
            seconds=self.args.clock_offset
        )

    def challenges(self, mode):
        digest = (
            f'Digest realm="fixture", nonce="{self.nonce}", qop="auth", algorithm=MD5'
        )
        basic = 'Basic realm="fixture"'
        return {
            "digest": [digest],
            "basic": [basic],
            "dual": [basic, digest],
            "missing": [],
            "malformed": [digest, 'Digest nonce="unterminated'],
        }[mode]

    def caps(self, channel):
        self.audit("caps-" + str(channel))
        table = {"caps[0].BitRateRange[0]": "64", "caps[0].BitRateRange[1]": "8192"}
        for i in (0, 1):
            prefix = "caps[0]." + self.slot(i) + ".Video."
            table.update(
                {
                    prefix + k: v
                    for k, v in {
                        "ResolutionTypes": "320x240,640x480,720P",
                        "CompressionTypes": "H.264,H.265",
                        "FPSMax": "13" if channel == 1 else "30",
                        "GOPMax": "120",
                    }.items()
                }
            )
        for kind in ("TimeTitle", "ChannelTitle"):
            if kind != "ChannelTitle" or not self.args.read_only_title:
                table[f"caps[0].VideoWidget.{kind}.EncodeBlend"] = "true"
        return table

    def change(self, values):
        for k in values:
            if not any(k in t for t in self.tables.values()):
                raise ValueError()
        for k, v in values.items():
            if k.startswith("VideoWidget["):
                self.audit(f"widget-write {k}={v}")
            if k.startswith("Audio"):
                self.audit(f"sound-write {k}={v}")
        self.audit("write-received")
        self.writes += 1
        if self.args.fault == "ignore":
            return
        for k, v in values.items():
            for table in self.tables.values():
                if k in table:
                    table[k] = v.replace(".", "") if k.endswith(".Compression") else v
        if self.args.fault == "side-effect" and self.writes == 1:
            self.tables["Encode"][self.prefix(0) + "GOP"] = "999"
        if self.args.fault == "stop":
            self.stopped = self.writes == 1
        if self.args.fault == "stop-always":
            self.stopped = True

    def profile(self, i):
        v = self.video(i)
        return f'<m:Profiles token="p{i}"><tt:Name>Synthetic {i}</tt:Name><tt:VideoSourceConfiguration token="s{i}"><tt:SourceToken>sensor</tt:SourceToken></tt:VideoSourceConfiguration><tt:VideoEncoderConfiguration token="v{i}"><tt:Name>Encoder {i}</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>{v["Compression"]}</tt:Encoding><tt:Resolution><tt:Width>{v["Width"]}</tt:Width><tt:Height>{v["Height"]}</tt:Height></tt:Resolution><tt:Quality>{v["Quality"]}</tt:Quality><tt:RateControl><tt:FrameRateLimit>{v["FPS"]}</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval><tt:BitrateLimit>{v["BitRate"]}</tt:BitrateLimit></tt:RateControl><tt:{v["Compression"]}><tt:GovLength>{v["GOP"]}</tt:GovLength><tt:{v["Compression"]}Profile>{"Main" if v["Compression"] == "H265" else self.h264_profile}</tt:{v["Compression"]}Profile></tt:{v["Compression"]}></tt:VideoEncoderConfiguration></m:Profiles>'

    def soap(self, op, req):
        if op == "GetSystemDateAndTime":
            d = self.utc()
            return f"<tt:UTCDateTime><tt:Time><tt:Hour>{d.hour}</tt:Hour><tt:Minute>{d.minute}</tt:Minute><tt:Second>{d.second}</tt:Second></tt:Time><tt:Date><tt:Year>{d.year}</tt:Year><tt:Month>{d.month}</tt:Month><tt:Day>{d.day}</tt:Day></tt:Date></tt:UTCDateTime>"
        if op == "GetDeviceInformation":
            return f"<m:Manufacturer>{escape(self.maker)}</m:Manufacturer><m:Model>{escape(self.model)}</m:Model>"
        if op == "GetCapabilities":
            if self.args.fault == "media-offport":
                return "<m:Capabilities><tt:Media><tt:XAddr>http://127.0.0.1:1/onvif</tt:XAddr></tt:Media></m:Capabilities>"
            if self.args.fault == "media-offhost":
                return "<m:Capabilities><tt:Media><tt:XAddr>http://127.0.0.2:1/service</tt:XAddr></tt:Media></m:Capabilities>"
            events_cap = (
                ""
                if self.args.no_events
                else f"<tt:Events><tt:XAddr>{self.origin}/onvif/event_service</tt:XAddr><tt:WSPullPointSupport>true</tt:WSPullPointSupport></tt:Events>"
            )
            return f"<m:Capabilities>{events_cap}<tt:Media><tt:XAddr>{self.origin}/onvif/media_service</tt:XAddr></tt:Media></m:Capabilities>"
        if op == "GetProfiles":
            return "".join(
                self.profile(i) for i in ((0,) if self.args.single_stream else (0, 1))
            )
        if op == "GetStreamUri":
            i = int(text(req, "ProfileToken")[1:])
            uri = (
                self.args.stream_uri
                or f"rtsp://{self.host}:{self.rtsp_port}/cam/realmonitor?channel={i + 1 if self.args.second_channel else 1}&subtype={0 if self.args.second_channel else i}"
            )
            # Dahua-family firmware (Lorex and others) adds its own parameters after the channel and subtype.
            if self.args.stream_query:
                uri += ("&" if "?" in uri else "?") + self.args.stream_query
            if self.args.fault == "stream-offhost":
                uri = f"rtsp://127.0.0.2:{self.rtsp_port}/stream"
            return f"<m:MediaUri><tt:Uri>{escape(uri)}</tt:Uri></m:MediaUri>"
        if op == "SetSynchronizationPoint":
            return ""
        if op == "GetVideoEncoderConfigurationOptions":
            ranges = "".join(
                f"<tt:{k}><tt:Min>1</tt:Min><tt:Max>{v}</tt:Max></tt:{k}>"
                for k, v in [
                    ("FrameRateRange", 30),
                    ("GovLengthRange", 120),
                    ("BitrateRange", 8192),
                ]
            )
            sizes = "".join(
                f"<tt:ResolutionsAvailable><tt:Width>{w}</tt:Width><tt:Height>{h}</tt:Height></tt:ResolutionsAvailable>"
                for w, h in [(320, 240), (640, 480), (1280, 720)]
            )
            return f"<m:Options><tt:QualityRange><tt:Min>1</tt:Min><tt:Max>6</tt:Max></tt:QualityRange><tt:H264>{sizes}{ranges}<tt:H264ProfilesSupported>Baseline</tt:H264ProfilesSupported></tt:H264><tt:H265>{sizes}{ranges}<tt:H265ProfilesSupported>Main</tt:H265ProfilesSupported></tt:H265></m:Options>"
        if op == "GetNTP":
            server = escape(self.tables["NTP"]["NTP.Address"])
            return f"<m:NTPInformation><tt:FromDHCP>false</tt:FromDHCP><tt:NTPManual><tt:Type>DNS</tt:Type><tt:DNSname>{server}</tt:DNSname></tt:NTPManual></m:NTPInformation>"
        if op == "GetOSDs":
            return "<m:OSDs><tt:TextString><tt:Type>DateAndTime</tt:Type></tt:TextString></m:OSDs>"
        if op == "SetVideoEncoderConfiguration":
            cfg = next(v for v in req.iter() if tag(v) == "Configuration")
            prefix = self.prefix(int(cfg.attrib["token"][1:]))
            fields = {
                "Width": "Width",
                "Height": "Height",
                "Encoding": "Compression",
                "Quality": "Quality",
                "FrameRateLimit": "FPS",
                "BitrateLimit": "BitRate",
                "GovLength": "GOP",
            }
            codec = text(cfg, "Encoding")
            parameters = next((n for n in cfg if tag(n) == codec), None)
            if (
                parameters is None
                or text(parameters, codec + "Profile")
                != {"H264": "Baseline", "H265": "Main"}.get(codec)
                or text(parameters, "GovLength") is None
            ):
                raise ValueError()
            self.change(
                {
                    prefix + leaf: text(cfg, key)
                    for key, leaf in fields.items()
                    if text(cfg, key) is not None
                }
            )
            return ""
        if op == "SetNTP":
            self.change(
                {
                    "NTP.Address": next(
                        v.text
                        for v in req.iter()
                        if tag(v) in ("DNSname", "IPv4Address", "IPv6Address")
                    )
                }
            )
            return ""
        if op == "GetServiceCapabilities":
            return '<m:Capabilities WSPullPointSupport="true" MaxPullPoints="4"/>'
        if op == "GetEventProperties":
            if self.args.events_deep_topics:
                depth = int(self.args.events_deep_topics)
                opening = "".join(f"<n{i}>" for i in range(depth))
                closing = "".join(f"</n{i}>" for i in reversed(range(depth)))
                topic_set = f'<wstop:TopicSet xmlns:wstop="{WSTOP}" xmlns:tns1="{TNS1}"><tns1:Deep>{opening}<Leaf wstop:topic="true"/>{closing}</tns1:Deep></wstop:TopicSet>'
            elif self.args.events_wide_topics:
                count = int(self.args.events_wide_topics)
                leaves = "".join(
                    f'<Item{i} wstop:topic="true"/>' for i in range(count)
                )
                topic_set = f'<wstop:TopicSet xmlns:wstop="{WSTOP}" xmlns:tns1="{TNS1}"><tns1:Wide>{leaves}</tns1:Wide></wstop:TopicSet>'
            else:
                topic_set = build_topic_set_xml(self.event_topics)
            return (
                "<m:TopicNamespaceLocation>http://www.onvif.org/onvif/ver10/topics/topicns.xml</m:TopicNamespaceLocation>"
                "<wsnt:FixedTopicSet>true</wsnt:FixedTopicSet>"
                f"{topic_set}"
                "<wsnt:TopicExpressionDialect>http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet</wsnt:TopicExpressionDialect>"
            )
        if op == "CreatePullPointSubscription":
            if self.args.events_create_delay_s:
                time.sleep(float(self.args.events_create_delay_s))
            now_mono = time.monotonic()
            for sid in [
                k for k, v in self.subscriptions.items() if v.closed or now_mono >= v.expires_mono
            ]:
                self.subscriptions.pop(sid, None)
            self.sub_seq += 1
            sub_id = f"sub-{self.sub_seq}"
            term_s = float(self.args.events_termination_s)
            sub = PullSubscription(sub_id, self.lock, term_s, self.event_timeline)
            self.subscriptions[sub_id] = sub
            self.audit(f"sub-live={len(self.subscriptions)}")
            now_dt = self.utc()
            term_dt = now_dt + datetime.timedelta(seconds=term_s)
            if self.args.events_subscribe_empty:
                return ""
            curr_xml = (
                ""
                if self.args.events_omit_current_time
                else f"<wsnt:CurrentTime>{iso_utc(now_dt)}</wsnt:CurrentTime>"
            )
            return (
                f'<m:SubscriptionReference><wsa:Address xmlns:wsa="{WSA}">{self.origin}/onvif/pullpoint/{sub_id}</wsa:Address></m:SubscriptionReference>'
                f"{curr_xml}"
                f"<wsnt:TerminationTime>{iso_utc(term_dt)}</wsnt:TerminationTime>"
            )
        raise ValueError()

    def render_notification(self, ev):
        topic = ev["topic"]
        extra_ns = ""
        if ":" in topic:
            prefix = topic.split(":", 1)[0]
            if prefix != "tns1":
                extra_ns = f' xmlns:{prefix}="http://example.invalid/topics/{escape(prefix)}"'
        utc_spec = ev.get("utc_time", "now")
        if utc_spec is None:
            utc_attr = ""
        elif utc_spec == "now":
            utc_attr = f' UtcTime="{iso_utc(self.utc())}"'
        else:
            utc_attr = f' UtcTime="{escape(str(utc_spec))}"'
        op_spec = ev.get("operation", "Changed")
        op_attr = f' PropertyOperation="{escape(str(op_spec))}"' if op_spec else ""
        attr_entities = {'"': "&quot;"}
        source_items = "".join(
            f'<tt:SimpleItem Name="{escape(str(i["name"]), attr_entities)}" Value="{escape(str(i["value"]), attr_entities)}"/>'
            for i in ev.get("source", [])
        )
        data_items = "".join(
            f'<tt:SimpleItem Name="{escape(str(i["name"]), attr_entities)}" Value="{escape(str(i["value"]), attr_entities)}"/>'
            for i in ev.get("data", [])
        )
        source_xml = f"<tt:Source>{source_items}</tt:Source>" if source_items else ""
        data_xml = f"<tt:Data>{data_items}</tt:Data>" if data_items else ""
        return (
            f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"{extra_ns}>'
            f'<wsnt:Topic Dialect="http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet">{escape(topic)}</wsnt:Topic>'
            f"<wsnt:Message><tt:Message{utc_attr}{op_attr}>{source_xml}{data_xml}</tt:Message></wsnt:Message>"
            "</wsnt:NotificationMessage>"
        )

    def pullpoint_soap(self, sub_id, op, req):
        with self.lock:
            sub = self.subscriptions.get(sub_id)
            now_mono = time.monotonic()
            if sub is None or sub.closed or now_mono >= sub.expires_mono:
                if sub is not None and not sub.closed and now_mono >= sub.expires_mono:
                    sub.closed = True
                    self.subscriptions.pop(sub_id, None)
                self.audit(f"{op}-expired")
                return None, None
            if op == "Renew":
                if self.args.events_renew_fault == "wrong-ns-expired":
                    self.audit("Renew-wrong-ns-expired")
                    return "RENEW_WRONG_NS_EXPIRED", ""
                if self.args.events_renew_fault == "header-expired":
                    self.audit("Renew-header-expired")
                    return "RENEW_HEADER_EXPIRED", ""
                if self.args.events_renew_delay_s:
                    time.sleep(float(self.args.events_renew_delay_s))
                    now_mono = time.monotonic()
                term_s = float(self.args.events_termination_s)
                if self.args.events_renew_extend_s is not None:
                    term_s = float(self.args.events_renew_extend_s)
                sub.expires_mono = now_mono + term_s
                if self.args.events_renew_drop:
                    self.audit("Renew-dropped-after-extend")
                    return "DROP_REPLY", None
                if self.args.events_renew_time_in_header:
                    return "RENEW_TIME_IN_HEADER", ""
                if self.args.events_renew_empty:
                    return WSNT, ""
                now_dt = self.utc()
                term_dt = now_dt + datetime.timedelta(seconds=term_s)
                curr_xml = (
                    ""
                    if self.args.events_omit_current_time
                    else f"<m:CurrentTime>{iso_utc(now_dt)}</m:CurrentTime>"
                )
                return (
                    WSNT,
                    f"<m:TerminationTime>{iso_utc(term_dt)}</m:TerminationTime>"
                    f"{curr_xml}",
                )
            if op == "Unsubscribe":
                if self.args.events_unsub_mode == "refuse":
                    self.audit("Unsubscribe-refused")
                    return "UNSUB_REFUSE", None
                if self.args.events_unsub_mode == "hang":
                    self.audit("Unsubscribe-hang")
                    return "UNSUB_HANG", None
                sub.closed = True
                self.subscriptions.pop(sub_id, None)
                self.audit(f"sub-live={len(self.subscriptions)}")
                sub.cond.notify_all()
                return WSNT, ""
            if op == "PullMessages":
                if self.args.events_pull_blob:
                    now_dt = self.utc()
                    remaining_s = max(0.0, sub.expires_mono - time.monotonic())
                    term_dt = now_dt + datetime.timedelta(seconds=remaining_s)
                    mode = self.args.events_pull_blob
                    if mode == "nested":
                        inner = '<wsnt:NotificationMessage><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        for _ in range(250):
                            inner = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed">{inner}</tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        msgs = inner
                    elif mode == "many-malformed":
                        one = '<wsnt:NotificationMessage><wsnt:Message><tt:Message PropertyOperation="Changed"/></wsnt:Message></wsnt:NotificationMessage>'
                        msgs = one * 1000
                    elif mode == "many-notifications":
                        one = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        msgs = one * 1000
                    elif mode == "many-items":
                        first = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        items = "".join(
                            f'<tt:SimpleItem Name="Item{i}" Value="1"/>' for i in range(1000)
                        )
                        second = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/MyRuleDetector/PeopleDetect</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data>{items}</tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        msgs = first + second
                    elif mode == "long-names":
                        first = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        long_name = "A" * 400
                        second = f'<wsnt:NotificationMessage xmlns:tns1="{TNS1}"><wsnt:Topic>tns1:RuleEngine/MyRuleDetector/PeopleDetect</wsnt:Topic><wsnt:Message><tt:Message PropertyOperation="Changed"><tt:Data><tt:SimpleItem Name="{long_name}" Value="true"/></tt:Data></tt:Message></wsnt:Message></wsnt:NotificationMessage>'
                        msgs = first + second
                    else:
                        msgs = ""
                    self.pull_ok_count += 1
                    return (
                        EVENTS,
                        f"<m:CurrentTime>{iso_utc(now_dt)}</m:CurrentTime>"
                        f"<m:TerminationTime>{iso_utc(term_dt)}</m:TerminationTime>"
                        f"{msgs}",
                    )
                if self.args.events_pull_fault == "failed-auth":
                    self.audit("PullMessages-fault-failed-auth")
                    return "FAULT_FAILED_AUTH", None
                if self.args.events_pull_fault == "unclassified":
                    self.audit("PullMessages-fault-unclassified")
                    return "FAULT_UNCLASSIFIED", None
                if self.args.events_pull_fault == "malformed":
                    self.audit("PullMessages-fault-malformed")
                    return "FAULT_MALFORMED", None
                if self.args.events_fail_pull:
                    self.audit("PullMessages-fail")
                    return "FAIL", None
                if (
                    self.args.events_pull_fail_after is not None
                    and self.pull_ok_count >= int(self.args.events_pull_fail_after)
                ):
                    self.audit("PullMessages-fail")
                    return "FAIL", None
                timeout_s = parse_iso_duration(text(req, "Timeout"), 10.0)
                if self.args.events_pull_hold_s is not None:
                    timeout_s = float(self.args.events_pull_hold_s)
                limit_text = text(req, "MessageLimit")
                limit = max(1, int(limit_text)) if limit_text else 32
                deadline = min(now_mono + timeout_s, sub.expires_mono)
                due = []
                while True:
                    now_mono = time.monotonic()
                    if sub.closed or now_mono >= sub.expires_mono:
                        if not sub.closed and now_mono >= sub.expires_mono:
                            sub.closed = True
                            self.subscriptions.pop(sub_id, None)
                            self.audit("PullMessages-expired")
                            return None, None
                        break
                    elapsed_ms = (now_mono - sub.created_mono) * 1000.0
                    while (
                        sub.next_index < len(sub.timeline)
                        and len(due) < limit
                        and float(sub.timeline[sub.next_index].get("at_ms", 0))
                        <= elapsed_ms
                    ):
                        due.append(sub.timeline[sub.next_index])
                        sub.next_index += 1
                    if due or now_mono >= deadline:
                        break
                    wait_s = deadline - now_mono
                    if sub.next_index < len(sub.timeline):
                        next_at_s = (
                            float(sub.timeline[sub.next_index].get("at_ms", 0)) / 1000.0
                        )
                        until_next = (sub.created_mono + next_at_s) - now_mono
                        wait_s = min(wait_s, max(0.005, until_next))
                    sub.cond.wait(timeout=wait_s)
                now_dt = self.utc()
                remaining_s = max(0.0, sub.expires_mono - time.monotonic())
                term_dt = now_dt + datetime.timedelta(seconds=remaining_s)
                msgs = "".join(self.render_notification(ev) for ev in due)
                self.pull_ok_count += 1
                curr_xml = (
                    ""
                    if self.args.events_omit_current_time
                    else f"<m:CurrentTime>{iso_utc(now_dt)}</m:CurrentTime>"
                )
                return (
                    EVENTS,
                    f"{curr_xml}"
                    f"<m:TerminationTime>{iso_utc(term_dt)}</m:TerminationTime>"
                    f"{msgs}",
                )
        raise ValueError()


class Handler(http.server.BaseHTTPRequestHandler):
    def setup(self):
        super().setup()
        if self.server.app.args.fault in (
            "anonymous-timeout",
            "anonymous-timeout-reuse",
            "challenge-body-timeout",
        ):
            self.protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, status, body="", headers=None):
        body = body.encode()
        self.send_response(status)
        for k, v in headers.items() if isinstance(headers, dict) else headers or []:
            self.send_header(k, v)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def auth(self, req=None):
        cam = self.server.app
        with cam.lock:
            if cam.failed >= cam.args.lock_after:
                self.reply(423, "AccountLocked")
                return False
            auth = self.headers.get("Authorization", "")
            if auth.startswith("Digest "):
                valid = cam.args.http_auth in ("digest", "dual") and digest_valid(
                    cam, self.command, self.path, auth
                )
            elif auth.startswith("Basic "):
                valid = (
                    cam.args.http_auth == "basic"
                    and auth
                    == "Basic "
                    + base64.b64encode(f"{cam.user}:{cam.password}".encode()).decode()
                )
            elif req is not None and text(req, "Username") is not None:
                nonce = base64.b64decode(text(req, "Nonce"))
                expected = base64.b64encode(
                    hashlib.sha1(
                        nonce + text(req, "Created").encode() + cam.password.encode()
                    ).digest()
                ).decode()
                created = datetime.datetime.fromisoformat(
                    text(req, "Created").replace("Z", "+00:00")
                )
                valid = (
                    abs((created - cam.utc()).total_seconds()) < 4
                    and text(req, "Username") == cam.user
                    and hmac.compare_digest(expected, text(req, "Password") or "")
                )
            else:
                self.reply(
                    401,
                    headers=[
                        ("WWW-Authenticate", v)
                        for v in cam.challenges(cam.args.http_auth)
                    ],
                )
                return False
            if cam.args.forget_login and os.path.exists(cam.args.forget_login):
                valid = False
            if not valid:
                cam.audit("login-refused")
                cam.failed += 1
                if cam.failed >= cam.args.lock_after:
                    self.reply(423)
                elif (
                    cam.args.reject_status == 401
                    and req is not None
                    and text(req, "Username") is not None
                    and cam.args.fault == "anonymous-timeout"
                ):
                    self.wsse_fault(
                        401, [("WWW-Authenticate", v) for v in cam.challenges("digest")]
                    )
                elif cam.args.reject_status == 401:
                    self.reply(
                        401,
                        headers=[
                            ("WWW-Authenticate", v)
                            for v in cam.challenges(cam.args.http_auth)
                        ],
                    )
                elif req is not None and text(req, "Username") is not None:
                    self.wsse_fault()
                else:
                    self.reply(403)
            return valid

    def wsse_fault(self, status=403, headers=None):
        self.reply(
            status,
            '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Subcode><s:Value>ter:NotAuthorized</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
            headers,
        )

    def drop_reply(self, challenge=False):
        self.send_response(401 if challenge else 200)
        if challenge:
            self.send_header(
                "WWW-Authenticate", self.server.app.challenges("digest")[0]
            )
        self.send_header("Content-Length", "512")
        self.end_headers()
        self.wfile.write(b"partial")
        self.wfile.flush()
        self.connection.shutdown(socket.SHUT_RDWR)

    def fault(self):
        fault = self.server.app.args.fault
        if fault == "slow":
            time.sleep(6)
        if fault == "drop":
            self.drop_reply()
            return True
        return False

    def do_GET(self):
        cam = self.server.app
        cam.audit("cgi-" + auth_scheme(self.headers.get("Authorization")))
        # Model firmware that drops the next request on a reused SOAP socket.
        if cam.args.fault == "anonymous-timeout-reuse" and getattr(
            self, "handled_soap", False
        ):
            self.close_connection = True
            cam.audit("cgi-reused-closed")
            return
        if cam.args.fault == "anonymous-timeout-reuse":
            if not self.headers.get("Authorization"):
                self.cgi_challenged = True
            elif not getattr(self, "cgi_challenged", False):
                cam.audit("cgi-challenge-socket-changed")
                self.reply(403)
                return
            else:
                self.cgi_challenged = False
        if self.fault():
            return
        if cam.args.onvif_only:
            self.reply(404)
            return
        u = urllib.parse.urlsplit(self.path)
        args = dict(urllib.parse.parse_qsl(u.query))
        widget = args.get("name") == "VideoWidget"
        if not (widget and cam.args.open_widget) and not self.auth():
            return
        if cam.args.hold_sound and "Audio" in u.query and os.path.exists(cam.args.hold_sound):
            cam.audit("sound-held")
            while os.path.exists(cam.args.hold_sound):
                time.sleep(0.02)
        try:
            with cam.lock:
                action = args.pop("action")
                if u.path == "/cgi-bin/encode.cgi" and action == "getConfigCaps":
                    table = cam.caps(int(args["channel"]))
                elif u.path == "/cgi-bin/configManager.cgi" and action == "getConfig":
                    if widget:
                        cam.widget_reads += 1
                        if cam.widget_reads == 6:
                            if cam.args.fault == "widget-race":
                                cam.tables["VideoWidget"]["VideoWidget[0].TimeTitle.EncodeBlend"] = "0"
                            if cam.args.hold_widget_read:
                                cam.audit("widget-held")
                                while os.path.exists(cam.args.hold_widget_read):
                                    time.sleep(0.02)
                    table = {
                        "table." + k: v for k, v in cam.tables[args["name"]].items()
                    }
                elif u.path == "/cgi-bin/configManager.cgi" and action == "setConfig":
                    # The account may log in and read but not change settings.
                    if cam.args.fault == "refuse-write":
                        self.reply(403)
                        return
                    if any(
                        "%" in field.split("=", 1)[0] for field in u.query.split("&")
                    ):
                        raise ValueError()
                    cam.change(args)
                    if cam.args.fault == "drop-write" and cam.writes == 1:
                        self.drop_reply()
                        return
                    self.reply(200, "OK")
                    return
                elif u.path == "/cgi-bin/devAudioOutput.cgi" and action == "getCollect":
                    table = {"result": "0" if cam.args.speaker in (None, "none") else "1"}
                else:
                    raise ValueError()
                self.reply(200, "\r\n".join(k + "=" + v for k, v in table.items()))
        except (KeyError, ValueError):
            self.reply(400)

    def do_POST(self):
        self.handled_soap = True
        cam = self.server.app
        if self.fault():
            return
        try:
            n = int(self.headers["Content-Length"])
            if not 0 < n < 1048576:
                raise ValueError()
            root = ET.fromstring(self.rfile.read(n))
            body = next(v for v in root.iter() if tag(v) == "Body")[0]
            op = tag(body)
            scheme = (
                "token"
                if text(root, "Username") is not None
                else auth_scheme(self.headers.get("Authorization"))
            )
            cam.audit(op + "-" + scheme)
            fault = cam.args.fault
            # The account may change the encoder but not the clock.
            if op == "SetNTP" and scheme == "digest" and fault == "refuse-ntp":
                self.reply(403)
                return
            if (
                op == "SetSynchronizationPoint"
                and scheme == "digest"
                and fault == "refuse-keyframe"
            ):
                self.reply(403)
                return
            if op == "SetSynchronizationPoint" and scheme == "digest":
                if fault == "keyframe-scheme":
                    self.reply(
                        401,
                        headers=[
                            ("WWW-Authenticate", v) for v in cam.challenges("basic")
                        ],
                    )
                    return
                if fault == "keyframe-body":
                    self.drop_reply()
                    return
                if fault == "keyframe-invalid":
                    self.reply(200, "<html/>")
                    return
            if op == "GetSystemDateAndTime":
                if fault == "time-404-timeout":
                    self.reply(404)
                    return
                if fault == "time-challenge":
                    self.reply(
                        401,
                        headers=[
                            ("WWW-Authenticate", v) for v in cam.challenges("digest")
                        ],
                    )
                    return
                if fault == "time-invalid":
                    self.reply(200, "<html/>")
                    return
                if fault == "redirect":
                    self.reply(302, headers={"Location": cam.origin + "/redirected"})
                    return
            if op == "GetDeviceInformation" and scheme == "anonymous":
                if fault in (
                    "anonymous-timeout",
                    "anonymous-timeout-reuse",
                    "challenge-body-timeout",
                    "challenge-lock-body",
                    "anonymous-body-timeout",
                ):
                    if fault in (
                        "anonymous-body-timeout",
                        "challenge-body-timeout",
                        "challenge-lock-body",
                    ):
                        challenge = fault != "anonymous-body-timeout"
                        self.send_response(401 if challenge else 200)
                        if challenge:
                            for value in cam.challenges(cam.args.http_auth):
                                self.send_header("WWW-Authenticate", value)
                        self.send_header("Content-Length", "512")
                        self.end_headers()
                        if fault == "challenge-lock-body":
                            self.wfile.write(b"AccountLocked")
                            self.wfile.flush()
                    # The entire request has arrived. Leave TCP open without delivering
                    # any more bytes until the client abandons the connection.
                    while self.connection.recv(1024):
                        pass
                    self.close_connection = True
                    return
                if fault in (
                    "digest-after-timeout",
                    "time-404-timeout",
                ):
                    time.sleep(6)
                    return
                if fault in ("anonymous-body", "challenge-body"):
                    self.drop_reply(fault == "challenge-body")
                    return
            if (
                op == "GetDeviceInformation"
                and scheme == "token"
                and fault == "digest-after-timeout"
            ):
                self.reply(
                    401,
                    headers=[("WWW-Authenticate", v) for v in cam.challenges("digest")],
                )
                return
            if (
                cam.args.wsse_only
                and op != "GetSystemDateAndTime"
                and text(root, "Username") is None
            ):
                self.wsse_fault()
                return
            # --anonymous-device answers the device service without a login; the media service still requires one.
            # --anonymous-onvif answers both without a login; RTSP still follows --rtsp-auth.
            anonymous = cam.args.anonymous_onvif or (
                cam.args.anonymous_device and self.path.endswith("device_service")
            )
            is_event_path = self.path.startswith(
                "/onvif/event_service"
            ) or self.path.startswith("/onvif/pullpoint/")
            if is_event_path and cam.args.no_events:
                self.reply(404)
                return
            if is_event_path and cam.args.events_hang:
                while self.connection.recv(1024):
                    pass
                self.close_connection = True
                return
            if op != "GetSystemDateAndTime" and not anonymous and not self.auth(root):
                return
            if scheme == "digest":
                send_stale = False
                with cam.lock:
                    if cam.args.events_stale_always == op:
                        send_stale = True
                    elif (
                        cam.args.events_stale_once == op
                        and op not in cam.stale_once_sent
                    ):
                        cam.stale_once_sent.add(op)
                        send_stale = True
                    if send_stale:
                        cam.nonce = secrets.token_hex(24)
                        stale_hdr = f'Digest realm="fixture", qop="auth", nonce="{cam.nonce}", algorithm=MD5, stale=true'
                if send_stale:
                    cam.audit(f"{op}-stale-challenge")
                    self.reply(401, headers=[("WWW-Authenticate", stale_hdr)])
                    return
            if op == "CreatePullPointSubscription" and cam.args.events_create_503 is not None:
                send_503 = False
                with cam.lock:
                    if cam.create_503_sent < int(cam.args.events_create_503):
                        cam.create_503_sent += 1
                        send_503 = True
                if send_503:
                    cam.audit("CreatePullPointSubscription-503")
                    self.reply(503, "Service Unavailable")
                    return
            if is_event_path and cam.args.events_auth_refuse:
                if scheme == "token":
                    self.wsse_fault()
                elif cam.args.reject_status == 401:
                    self.reply(
                        401,
                        headers=[
                            ("WWW-Authenticate", v)
                            for v in cam.challenges(cam.args.http_auth)
                        ],
                    )
                else:
                    self.reply(403)
                return
            if is_event_path and cam.args.events_401_no_challenge:
                self.reply(401)
                return
            if is_event_path and cam.args.events_401_changed_challenge:
                self.reply(
                    401,
                    headers=[
                        (
                            "WWW-Authenticate",
                            'Digest realm="ChangedRealm", qop="auth", nonce="changed-nonce", algorithm=SHA-256',
                        )
                    ],
                )
                return
            if is_event_path and cam.args.events_fault_failed_auth:
                self.reply(
                    500,
                    '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>wsse:FailedAuthentication</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                )
                return
            if is_event_path and cam.args.events_fault_unclassified:
                self.reply(
                    500,
                    '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>ter:InternalError</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                )
                return
            if is_event_path and cam.args.events_malformed_reply:
                self.reply(200, "<broken>not-valid-soap")
                return
            if is_event_path and cam.args.events_timeout_after_auth:
                time.sleep(float(cam.args.events_timeout_after_auth))
                self.close_connection = True
                return
            if (
                is_event_path
                and cam.args.events_refuse_after_pull is not None
                and cam.pull_ok_count >= int(cam.args.events_refuse_after_pull)
            ):
                self.reply(403)
                return
            if self.path.startswith("/onvif/pullpoint/"):
                sub_id = self.path.split("/onvif/pullpoint/", 1)[1].split("?", 1)[0]
                ns, result = cam.pullpoint_soap(sub_id, op, body)
                if ns == "RENEW_WRONG_NS_EXPIRED":
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:other="http://other.invalid/faults">'
                        '<s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value>'
                        '<s:Subcode><s:Value>other:ResourceUnknownFault</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                if ns == "RENEW_HEADER_EXPIRED":
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsrf-rw="http://docs.oasis-open.org/wsrf/rw-2">'
                        '<s:Header><s:Fault><s:Code><s:Value>s:Sender</s:Value>'
                        '<s:Subcode><s:Value>wsrf-rw:ResourceUnknownFault</s:Value></s:Subcode></s:Code></s:Fault></s:Header>'
                        '<s:Body/></s:Envelope>',
                    )
                    return
                if ns == "RENEW_TIME_IN_HEADER":
                    now_dt = cam.utc()
                    term_dt = now_dt + datetime.timedelta(seconds=60)
                    self.reply(
                        200,
                        f'<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsnt="{WSNT}" xmlns:m="{WSNT}">'
                        f'<s:Header><wsnt:CurrentTime>{iso_utc(now_dt)}</wsnt:CurrentTime><wsnt:TerminationTime>{iso_utc(term_dt)}</wsnt:TerminationTime></s:Header>'
                        f'<s:Body><m:RenewResponse/></s:Body></s:Envelope>',
                    )
                    return
                if ns == "DROP_REPLY":
                    self.drop_reply()
                    return
                if ns == "FAULT_FAILED_AUTH":
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>wsse:FailedAuthentication</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                if ns == "FAULT_UNCLASSIFIED":
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>ter:InternalError</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                if ns == "FAULT_MALFORMED":
                    self.reply(200, "<broken>not-valid-soap")
                    return
                if ns == "UNSUB_REFUSE":
                    self.reply(403)
                    return
                if ns == "UNSUB_HANG":
                    time.sleep(5.0)
                    self.close_connection = True
                    return
                if ns == "FAIL":
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:ter="http://www.onvif.org/ver10/error"><s:Body><s:Fault><s:Code><s:Value>s:Receiver</s:Value><s:Subcode><s:Value>ter:InternalError</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                if result is None:
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"><s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>wsrf-r:ResourceUnknownFault</s:Value></s:Subcode></s:Code></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                self.reply(
                    200,
                    f'<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="{TT}" xmlns:wsnt="{WSNT}" xmlns:m="{ns}"><s:Body><m:{op}Response>{result}</m:{op}Response></s:Body></s:Envelope>',
                )
                return
            with cam.lock:
                result = cam.soap(op, body)
            if self.path.startswith("/onvif/event_service"):
                if op == "CreatePullPointSubscription" and cam.args.events_subscribe_addr_in_header:
                    now_dt = cam.utc()
                    term_dt = now_dt + datetime.timedelta(seconds=60)
                    self.reply(
                        200,
                        f'<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="{WSA}" xmlns:wsnt="{WSNT}" xmlns:m="{EVENTS}">'
                        f'<s:Header><m:SubscriptionReference><wsa:Address>{cam.origin}/onvif/pullpoint/header-only</wsa:Address></m:SubscriptionReference>'
                        f'<wsnt:CurrentTime>{iso_utc(now_dt)}</wsnt:CurrentTime><wsnt:TerminationTime>{iso_utc(term_dt)}</wsnt:TerminationTime></s:Header>'
                        f'<s:Body><m:CreatePullPointSubscriptionResponse/></s:Body></s:Envelope>',
                    )
                    return
                if op == "CreatePullPointSubscription" and cam.args.events_create_expiry_fault:
                    self.reply(
                        500,
                        '<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope">'
                        '<s:Body><s:Fault><s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>wsrf-rw:ResourceUnknownFault</s:Value></s:Subcode></s:Code>'
                        '<s:Reason><s:Text xml:lang="en">ResourceUnknownFault UnableToGetMessagesFault</s:Text></s:Reason></s:Fault></s:Body></s:Envelope>',
                    )
                    return
                ns = EVENTS
            elif self.path.endswith("device_service"):
                ns = DEVICE
            else:
                ns = MEDIA
            self.reply(
                200,
                f'<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="{TT}" xmlns:wsnt="{WSNT}" xmlns:m="{ns}"><s:Body><m:{op}Response>{result}</m:{op}Response></s:Body></s:Envelope>',
            )
        except (ValueError, KeyError, IndexError, StopIteration, ET.ParseError):
            self.reply(400)


def digest_valid(cam, method, path, auth):
    if not auth.startswith("Digest "):
        return False
    a = urllib.request.parse_keqv_list(urllib.request.parse_http_list(auth[7:]))
    # --also-user accepts a second username with the same password, for a renamed account.
    user = a.get("username")
    if user not in (cam.user, cam.args.also_user):
        return False
    h1 = md5(f"{user}:fixture:{cam.password}")
    h2 = md5(f"{method}:{path}")
    expected = md5(f"{h1}:{cam.nonce}:{a.get('nc')}:{a.get('cnonce')}:auth:{h2}")
    return (
        a.get("uri") == path
        and a.get("nonce") == cam.nonce
        and hmac.compare_digest(expected, a.get("response", ""))
    )


def ws(cam, sock):
    while True:
        data, peer = sock.recvfrom(65535)
        try:
            root = ET.fromstring(data)
            msg = text(root, "MessageID")
            if not msg or not any(tag(v) == "Probe" for v in root.iter()):
                continue
            reply = f'<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery"><s:Header><a:RelatesTo>{escape(msg)}</a:RelatesTo></s:Header><s:Body><d:ProbeMatches><d:ProbeMatch><a:EndpointReference><a:Address>{cam.epr}</a:Address></a:EndpointReference><d:Scopes>onvif://www.onvif.org/hardware/{escape(cam.args.hardware)}</d:Scopes><d:XAddrs>{cam.origin}/onvif/device_service</d:XAddrs></d:ProbeMatch></d:ProbeMatches></s:Body></s:Envelope>'
            sock.sendto(reply.encode(), peer)
        except ET.ParseError:
            pass


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--clock-only", action="store_true", help="omit the channel-title switch")
    p.add_argument("--read-only-title", action="store_true")
    p.add_argument("--malformed-title", action="store_true")
    p.add_argument("--forget-login", help="while this file exists, the right login is refused")
    p.add_argument("--sound", action="store_true", help="answer for the microphone's settings")
    p.add_argument("--speaker-volume", action="store_true", help="--sound, and the speaker's volume")
    p.add_argument("--hold-sound", help="while this file exists, a sound setting's answer waits")
    p.add_argument("--open-widget", action="store_true")
    p.add_argument("--hold-widget-read")
    for opt in ("http", "ws", "rtsp"):
        p.add_argument("--" + opt + "-port", type=int, default=0)
    p.add_argument(
        "--fault",
        choices=[
            "none",
            "slow",
            "drop",
            "skip",
            "ignore",
            "stop",
            "stop-always",
            "drop-write",
            "side-effect",
            "widget-race",
            "anonymous-timeout",
            "anonymous-timeout-reuse",
            "challenge-body-timeout",
            "challenge-lock-body",
            "anonymous-body-timeout",
            "digest-after-timeout",
            "anonymous-body",
            "challenge-body",
            "time-challenge",
            "time-invalid",
            "keyframe-body",
            "keyframe-scheme",
            "keyframe-invalid",
            "time-404-timeout",
            "refuse-keyframe",
            "refuse-write",
            "refuse-ntp",
            "refuse-setup",
            "lock-setup",
            "redirect",
            "media-offhost",
            "media-offport",
            "stream-offhost",
            "play-timeout",
            "rtp-loss",
            "open-gap",
            "wire-fps",
            "wire-size",
            "wire-codec",
            "wire-cap",
        ],
        default="none",
    )
    p.add_argument(
        "--main-size",
        default="640x480",
        help="The main stream's size, WxH (the sub stream stays 320x240)",
    )
    p.add_argument("--main-codec", choices=["H264", "H265"], default="H264")
    p.add_argument(
        "--main-fps",
        type=int,
        default=10,
        help="The main stream's frame rate (default 10)",
    )
    p.add_argument(
        "--main-gop",
        type=int,
        default=5,
        help="The main stream's base keyframe interval in frames (default 5)",
    )
    p.add_argument(
        "--main-key-gaps",
        help="Comma-separated whole multiples of --main-gop between consecutive main keyframes, cycling (e.g. 4,2,1)",
    )
    p.add_argument("--main-picture-limit", type=int, help="Stop sending main video after this many pictures per connection")
    p.add_argument("--sub-start-file", help="Wait for this file before sending sub video")
    p.add_argument("--clock-offset", type=int, default=0)
    p.add_argument("--alternate-origin", action="store_true")
    p.add_argument(
        "--teardown", choices=["normal", "close", "refuse", "lock"], default="normal"
    )
    p.add_argument("--reject-status", type=int, choices=[401, 403], default=403)
    p.add_argument(
        "--http-auth",
        choices=["digest", "basic", "dual", "malformed", "missing"],
        default="digest",
    )
    p.add_argument(
        "--rtsp-auth",
        choices=["digest", "basic", "dual", "malformed", "none"],
        default="digest",
    )
    p.add_argument("--viewer-limit", action="store_true")
    p.add_argument("--second-channel", action="store_true")
    p.add_argument("--single-stream", action="store_true")
    p.add_argument("--late-basic", action="store_true")
    p.add_argument("--rtsp-reject", action="store_true")
    p.add_argument("--lock-after", type=int, default=2)
    p.add_argument("--onvif-only", action="store_true")
    p.add_argument("--wsse-only", action="store_true")
    p.add_argument("--anonymous-device", action="store_true")
    p.add_argument("--anonymous-onvif", action="store_true")
    p.add_argument("--also-user")
    p.add_argument(
        "--hardware",
        default="Synthetic",
        help="The model the discovery reply's hardware scope names, as sent (percent-encoded for a space)",
    )
    p.add_argument(
        "--stream-query",
        help="Query parameters appended to every stream URI, as a Dahua-family camera adds unicast=true&proto=Onvif",
    )
    p.add_argument(
        "--stream-uri",
        help="Optional loopback RTSP URL supplied by a separate camsim process",
    )
    p.add_argument(
        "--speaker",
        choices=["none", *SPEAKERS],
        help="How it answers when asked for a way to talk (none: 404, as a camera with only a microphone does); without this it ignores the question",
    )
    p.add_argument("--speaker-evicts", action="store_true", help="Opening the speaker throws out every connection with video")
    p.add_argument("--talk-log", help="Write down what the speaker is asked and sent, one JSON object a line")
    p.add_argument("--no-events", action="store_true")
    p.add_argument("--events-auth-refuse", action="store_true")
    p.add_argument("--events-401-no-challenge", action="store_true")
    p.add_argument("--events-401-changed-challenge", action="store_true")
    p.add_argument("--events-fault-failed-auth", action="store_true")
    p.add_argument("--events-fault-unclassified", action="store_true")
    p.add_argument("--events-malformed-reply", action="store_true")
    p.add_argument("--events-timeout-after-auth", type=float)
    p.add_argument("--events-pull-fault", choices=["failed-auth", "unclassified", "malformed"])
    p.add_argument("--events-unsub-mode", choices=["normal", "refuse", "hang"], default="normal")
    p.add_argument("--events-pull-hold-s", type=float)
    p.add_argument(
        "--events-pull-blob",
        choices=["nested", "many-notifications", "many-malformed", "many-items", "long-names"],
    )
    p.add_argument("--events-refuse-after-pull", type=int)
    p.add_argument("--events-fail-pull", action="store_true")
    p.add_argument("--events-pull-fail-after", type=int)
    p.add_argument("--events-deep-topics", type=int)
    p.add_argument("--events-wide-topics", type=int)
    p.add_argument("--events-hang", action="store_true")
    p.add_argument("--events-file")
    p.add_argument("--events-json")
    p.add_argument("--events-topics")
    p.add_argument("--events-subscribe-empty", action="store_true")
    p.add_argument("--events-subscribe-addr-in-header", action="store_true")
    p.add_argument("--events-create-expiry-fault", action="store_true")
    p.add_argument("--events-renew-empty", action="store_true")
    p.add_argument("--events-renew-time-in-header", action="store_true")
    p.add_argument("--events-renew-drop", action="store_true")
    p.add_argument("--events-renew-delay-s", type=float)
    p.add_argument("--events-renew-extend-s", type=float)
    p.add_argument("--events-stale-once")
    p.add_argument("--events-stale-always")
    p.add_argument("--events-create-503", type=int)
    p.add_argument("--events-create-delay-s", type=float)
    p.add_argument("--events-omit-current-time", action="store_true")
    p.add_argument(
        "--events-renew-fault",
        choices=["wrong-ns-expired", "header-expired"],
    )
    p.add_argument("--events-termination-s", type=float, default=60.0)
    return p


def main():
    p = parser()
    args = p.parse_args()
    if args.main_fps < 1:
        p.error("--main-fps must be at least 1")
    if args.main_gop < 1:
        p.error("--main-gop must be at least 1")
    if args.main_key_gaps is not None:
        try:
            multiples = [
                int(part.strip())
                for part in args.main_key_gaps.split(",")
                if part.strip()
            ]
        except ValueError:
            p.error("--main-key-gaps must be comma-separated positive integers")
        if not multiples or any(m < 1 for m in multiples):
            p.error("--main-key-gaps must be comma-separated positive integers")
    if (
        args.stream_uri
        and urllib.parse.urlsplit(args.stream_uri).hostname != "127.0.0.1"
    ):
        p.error("--stream-uri requires loopback")
    cam = Camera(args)
    cam.check_digest = lambda method, uri, value: digest_valid(cam, method, uri, value)
    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.http_port), Handler)
    rtsp = Server(("127.0.0.1", args.rtsp_port), Rtsp)
    server.app = rtsp.app = cam
    cam.rtsp_port = rtsp.server_address[1]
    threading.Thread(target=rtsp.serve_forever, daemon=True).start()
    cam.origin = f"http://127.0.0.1:{server.server_port}"
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", args.ws_port))
    threading.Thread(target=ws, args=(cam, sock), daemon=True).start()
    print(
        json.dumps(
            {
                "http": server.server_port,
                "rtsp": cam.rtsp_port,
                "ws": sock.getsockname()[1],
            }
        ),
        flush=True,
    )
    server.serve_forever()


if __name__ == "__main__":
    main()
