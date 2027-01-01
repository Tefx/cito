#!/usr/bin/env python3
"""purpose: Capture the macOS companion gallery for visual sign-off.
usage: python3 tools/capture_screenshots.py --ui-binary PATH; see tools/README.md.
effects: Runs only the supplied companion over private pipes, captures real windows,
         and writes PNG evidence under target/route-b-signoff/screenshots by default.
requires: Python 3.9+; live capture also needs macOS, swiftc, Pillow, an unlocked
          2× display, preauthorized Screen Recording, and a desktop operator.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from dataclasses import dataclass, replace
import json
import os
from pathlib import Path
import plistlib
from shutil import copy2, copyfile
import subprocess
import sys
import tempfile
import threading
import time

from screenshot_fixture import (INVITE_URL, LONG_ACTIVITY_HUB, ONBOARDING_APPS, ONBOARDING_HUB, ONBOARDING_INBOX,
                                OUTBOUND_VIEWS, REVIEWED_INVITE, UPDATE_FAILURES, ndjson, response, state, validate)
from wcag_contrast import audit, digest, png_srgb, ratio

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUTPUT = ROOT / "target/route-b-signoff/screenshots"


@dataclass(frozen=True)
class Shot:
    key: str
    label: str
    surface: str
    appearance: str
    instructions: str
    text: str
    control: str
    overlay: str | None = None
    size: tuple[int, int] | None = None
    backdrop: int | None = None
    reduce_transparency: bool = False
    legacy_scrollbars: bool = False
    urgent: bool = False
    control_kind: str = "ui_component"
    scenario: str | None = None

    @property
    def checks(self):
        return {self.text: "normal_text", self.control: self.control_kind,
                **REPAIR_CHECKS.get(self.key, {}), **OPTION_C_CHECKS.get(self.scenario, {}),
                **ONBOARDING_CHECKS.get(self.scenario, {})}


REPAIR_CHECKS = {
    "a01": {"Dark popover backing on white": "ui_component"},
    "a03": {"Command-K hint": "normal_text", "Auto track vs surround": "ui_component", "Auto thumb vs track": "ui_component",
            "Discovery chevron": "ui_component", "Reload label": "normal_text"},
    "a06": {"Listen label": "normal_text", "Discovery chevron": "ui_component"},
    "b05": {"Listen label": "normal_text", "Reload label": "normal_text"},
    "d01": {"Repair label": "normal_text", "Selected tab text": "normal_text", "Unselected Channels text": "normal_text",
            "Remote MCP guidance": "normal_text", "Installed version": "normal_text", "Login checkbox border": "ui_component"},
    "d10": {"Link label": "normal_text"},
    "d16": dict.fromkeys(("Hub Services heading", "Delivery Mode label", "Save Service label", "Editing label", "Setup Guide label"),
                         "normal_text"),
    "b02": {"Coverage chevron": "ui_component", "Available on This Mac": "normal_text",
            "Management chevron": "ui_component", "Listen label": "normal_text", "Reload label": "normal_text"},
    "b03": {"Coverage chevron": "ui_component", "Available on This Mac": "normal_text"},
    "c01": {"Untrusted note outline": "ui_component"},
    "c02": {"Unselected timestamp": "normal_text", "Held reason": "normal_text"},
    "c03": {"Unselected timestamp": "normal_text"},
    "c04": {"Clear History action label": "normal_text"},
    "d02": {"Selected tab text": "normal_text", "Shared Inbox guidance": "normal_text",
            "Attachment guidance": "normal_text", "Installed version": "normal_text",
            "Login checkbox border": "ui_component", "Login checkbox checkmark": "ui_component"},
    "d03": {"Suggested Hub name": "normal_text"},
}


# Reviewed 2× backing-store coordinates. Live captures and different OS layouts
# must be reviewed afresh. No backing-store sample exists for tracking menu text.
BACKING_STORE_PAIRS = {
    "a01": {"Session title on material": ([206, 396], [208, 398]), "Status control on material": ([369, 341], [370, 330]),
            "Dark popover backing on white": ([1, 798], [1, 822])},
    "a02": {"Session title on material": ([207, 396], [208, 398]), "Status control on material": ([369, 341], [370, 330])},
    "a03": {"Session title on material": ([206, 395], [206, 397]), "Status control on material": ([369, 341], [370, 330]),
            "Command-K hint": ([362, 218], [359, 218]), "Auto track vs surround": ([571, 342], [548, 342]),
            "Auto thumb vs track": ([607, 341], [571, 342]),
            "Discovery chevron": ([33, 695], [48, 700]), "Reload label": ([594, 650], [663, 647])},
    "a04": {"Degraded warning text": ([196, 199], [193, 200]), "Review control": ([527, 127], [529, 127])},
    "a05": {"More control": ([666, 410], [663, 409])},
    "a06": {"Reload command": ([569, 495], [649, 485]), "More in Quick Search": ([28, 1029], [305, 1038]),
            "Listen label": ([579, 581], [649, 584]), "Discovery chevron": ([29, 400], [54, 404])},
    "a07": {"Approval count": ([68, 106], [298, 110]), "Warning mark": ([51, 50], [63, 53])},
    "a08": {"Device count": ([567, 36], [555, 43]), "Device chevron": ([26, 401], [47, 405])},
    "b01": {"Duplicate route context": ([303, 318], [308, 318]), "Search field boundary": ([400, 16], [400, 11])},
    "b02": {"Inspector group label": ([808, 375], [811, 375]), "Inspector control": ([1456, 377], [1458, 377]),
            "Coverage chevron": ([30, 164], [31, 166]), "Available on This Mac": ([131, 572], [133, 571]),
            "Management chevron": ([745, 419], [765, 428]), "Listen label": ([606, 642], [672, 652]),
            "Reload label": ([598, 740], [672, 750])},
    "b03": {"To destination": ([220, 807], [222, 807]), "Composer focus boundary": ([450, 830], [450, 828]),
            "Coverage chevron": ([30, 164], [31, 166]), "Available on This Mac": ([135, 571], [133, 571])},
    "b04": {"Filtered device label": ([567, 97], [567, 95]), "Device filter control": ([783, 96], [781, 95])},
    "b05": {"List row text": ([167, 284], [168, 282]), "Search field boundary": ([400, 16], [400, 11]),
            "Listen label": ([536, 642], [604, 651]), "Reload label": ([528, 740], [604, 750])},
    "b06": {"Human identity": ([669, 187], [911, 196]), "Copy address": ([1279, 249], [1338, 253])},
    "b07": {"To destination": ([18, 787], [441, 796]), "Pinned indicator": ([1279, 798], [1273, 800])},
    "c01": {"Expiring soon text": ([319, 341], [317, 341]), "Urgent card outline": ([300, 319], [300, 313]),
            "Untrusted note outline": ([500, 377], [500, 373])},
    "c02": {"Held pill text": ([257, 281], [255, 281]), "Mark Read control": ([699, 267], [693, 267]),
            "Unselected timestamp": ([264, 389], [265, 387]), "Held reason": ([1093, 350], [1091, 350])},
    "c03": {"Reply destination text": ([759, 1025], [757, 1025]), "Reply focus boundary": ([900, 1048], [900, 1046]),
            "Unselected timestamp": ([264, 389], [265, 387])},
    "c04": {"Confirmation scope text": ([194, 466], [192, 466]), "Confirmation control": ([380, 570], [378, 570]),
            "Clear History action label": ([140, 568], [140, 571])},
    "c05": {"Destination": ([18, 434], [330, 441]), "Reader actions": ([288, 136], [312, 136])},
    "d01": {"App status text": ([1084, 377], [1197, 380]), "Selected tab indicator": ([485, 45], [486, 43]),
            "Selected tab text": ([487, 86], [489, 83]), "Unselected Channels text": ([655, 82], [659, 81]),
            "Remote MCP guidance": ([312, 898], [1021, 903]), "Installed version": ([1024, 1080], [1023, 1081]),
            "Login checkbox border": ([38, 1081], [17, 1081]), "Repair label": ([1123, 480], [1195, 487])},
    "d02": {"Personal destination text": ([122, 630], [241, 638]), "Channel control": ([1233, 657], [1256, 658]),
            "Selected tab text": ([653, 83], [656, 81]), "Shared Inbox guidance": ([333, 324], [335, 324]),
            "Attachment guidance": ([65, 465], [625, 474]), "Installed version": ([1024, 1080], [1022, 1082]),
            "Login checkbox border": ([44, 1068], [17, 1081]), "Login checkbox checkmark": ([39, 1081], [37, 1080])},
    "d03": {"Hub form label": ([143, 430], [145, 430]), "Hub form control": ([867, 432], [871, 428]),
            "Suggested Hub name": ([859, 277], [861, 277])},
    "d04": {"Update version text": ([810, 190], [810, 192]), "Update control": ([692, 668], [690, 668])},
    "d05": {"Guide text": ([66, 366], [995, 369]), "Dismiss guide icon": ([1239, 313], [1266, 323])},
    "d06": {"Stopped status": ([1073, 943], [1161, 947]), "Sharing Options chevron": ([73, 996], [94, 1004])},
    "d07": {"MCP URL text": ([66, 1166], [380, 1174]), "Address picker indicator": ([413, 1026], [435, 1030])},
    "d08": {"Hub form label": ([63, 346], [233, 354]), "Hub form control": ([866, 350], [887, 354])},
    "d09": {"Join guidance": ([62, 125], [845, 130]), "Review clipboard control": ([87, 234], [375, 241])},
    "d10": {"Read-only delivery mode": ([1041, 1157], [1156, 1151]), "Replace Credentials": ([1068, 1024], [1281, 1030]),
            "Link label": ([1085, 834], [1227, 840])},
    "d11": {"Invite endpoint": ([599, 590], [568, 580]), "Prompt Guard indicator": ([878, 728], [877, 718])},
    "d12": {"Unspecified update failure": ([152, 431], [155, 411]), "Download Manually link": ([279, 526], [252, 520])},
    "d13": {"Update check diagnostic": ([152, 431], [155, 411]), "Check Again label": ([63, 668], [45, 662])},
    "d14": {"Update install diagnostic": ([152, 431], [155, 411]), "Download Manually link": ([279, 526], [252, 520])},
    "d15": {"Environment override text": ([76, 595], [61, 590]), "Agent Management chevron": ([57, 303], [51, 296])},
    "d16": {"Environment-managed Delivery Mode": ([1280, 909], [819, 912]), "Cancel label": ([1004, 982], [961, 984]),
            "Hub Services heading": ([226, 676], [36, 669]), "Delivery Mode label": ([237, 910], [62, 912]),
            "Save Service label": ([1229, 992], [1109, 984]), "Editing label": ([1275, 761], [1209, 763]),
            "Setup Guide label": ([237, 1058], [94, 1055])},
    "light/c02": {"Reader actions ellipsis": ([899, 267], [899, 271])},
    "dark/c02": {"Reader actions ellipsis": ([899, 267], [899, 271])},
    "light/b03": {"Sent reference": ([197, 197], [196, 198]), "Maintenance warning": ([528, 229], [530, 229]),
                  "Dismiss label": ([131, 272], [129, 272]), "Partial coverage notice": ([33, 370], [255, 372])},
    "dark/b03": {"Sent reference": ([197, 197], [195, 197]), "Maintenance warning": ([527, 229], [525, 229]),
                 "Dismiss label": ([131, 272], [129, 272]), "Partial coverage notice": ([252, 372], [255, 372])},
    "light/sharing": {"Stopped status": ([1073, 801], [1161, 807]), "Account name": ([91, 178], [89, 178]),
                      "Sharing Options label": ([102, 859], [300, 862]), "Agent Management chevron": ([54, 464], [53, 466])},
    "dark/sharing": {"Stopped status": ([1073, 801], [1161, 807]), "Account name": ([91, 179], [89, 179]),
                     "Sharing Options label": ([102, 859], [300, 862]), "Agent Management chevron": ([54, 464], [53, 466])},
}

CONTROL_CHECKS = {
    "c02": {"Reader actions ellipsis": "ui_component"},
    "b03": {label: "normal_text" for label in ("Sent reference", "Maintenance warning", "Dismiss label", "Partial coverage notice")},
    "sharing": {"Stopped status": "normal_text", "Account name": "normal_text", "Sharing Options label": "normal_text",
                "Agent Management chevron": "ui_component"},
}


@dataclass(frozen=True)
class ControlShot:
    key: str
    checks: dict[str, str]


CONTROLS = [ControlShot(f"{appearance}/{key}", checks)
            for appearance in ("light", "dark") for key, checks in CONTROL_CHECKS.items()]


SHOTS = (
    Shot("a01", "Dark menu on pure white", "Popover", "Dark", "Open the status popover over a pure white desktop.",
         "Session title on material", "Status control on material", backdrop=255),
    Shot("a02", "Dark menu on pure black", "Popover", "Dark", "Open the status popover over a pure black desktop.",
         "Session title on material", "Status control on material", backdrop=0),
    Shot("a03", "Light menu on dark", "Popover", "Light", "Open the status popover over a pure black desktop.",
         "Session title on material", "Status control on material", backdrop=0),
    Shot("a04", "Degraded + approval + available", "Popover", "Dark",
         "Show the work Hub sign-in warning, choose a pending approval, and expand the remote fleet rail.",
         "Degraded warning text", "Review control", urgent=True),
    Shot("a05", "Session More menu", "Popover", "Dark", "Open a session’s native More (⋯) menu and leave it tracking.",
         "Menu item text", "More control", overlay="menu"),
    Shot("a06", "Dense fleet, scrolled to discovery", "Popover", "Dark",
         "Expand the fleet and Available on This Mac. Scroll the fleet to its end; header, entrances and Quit must remain visible.",
         "Reload command", "More in Quick Search", urgent=True),
    Shot("a07", "Approval-only warning on a healthy Hub", "Popover", "Light",
         "Show the status mark with one pending approval and no connection warnings.", "Approval count", "Warning mark"),
    Shot("a08", "Selected remote device", "Popover", "Light",
         "Select the online Review Laptop; keep This Mac controls without its session rows.", "Device count", "Device chevron"),
    Shot("b01", "Transient Quick Search", "Directory", "Dark",
         "From another app press Control–Option–K. Search Release Review; show both distinct routes and no composer.",
         "Duplicate route context", "Search field boundary"),
    Shot("b02", "Split Directory and Inspector", "Directory", "Light",
         "Open full Directory (not Quick Search), resize to 780×520 pt, and select a row with the grouped Inspector visible.",
         "Inspector group label", "Inspector control", size=(780, 520)),
    Shot("b03", "On-demand composer", "Directory", "Light",
         "Select a messageable session; press Shift–Return. Type a draft without sending. Show intact To and expanded composer.",
         "To destination", "Composer focus boundary"),
    Shot("b04", "Narrow Directory device filter", "Directory", "Dark",
         "Resize full Directory to 540×420 pt and filter by a device; make its selected filter visible.",
         "Filtered device label", "Device filter control", size=(540, 420)),
    Shot("b05", "Reduce Transparency", "Directory", "Dark",
         "Enable Reduce Transparency in the disposable desktop account; open Directory with opaque surfaces.",
         "List row text", "Search field boundary", reduce_transparency=True),
    Shot("b06", "N08: Non-messageable peer", "Directory", "Light",
         "Select the non-messageable Human; verify Message is absent, not disabled.", "Human identity", "Copy address"),
    Shot("b07", "N14: Pinned draft while browsing", "Directory", "Light",
         "Compose to one session, then select a different session; verify the address appears once.", "To destination", "Pinned indicator"),
    Shot("c01", "Urgent approval + Markdown", "Inbox", "Dark",
         "Open a split Inbox and select the v111 message. Show its code block and list, plus the urgent approval and remote note.",
         "Expiring soon text", "Urgent card outline", urgent=True),
    Shot("c02", "Held + explicit Mark Read", "Inbox", "Light",
         "Keep the v111 message unread and show both the Held pill and the explicit Mark Read action in split Inbox.",
         "Held pill text", "Mark Read control"),
    Shot("c03", "Inline reply", "Inbox", "Light",
         "Open an eligible message and activate its in-place Reply. Type an unsent draft without opening another surface.",
         "Reply destination text", "Reply focus boundary"),
    Shot("c04", "Narrow Inbox CAS confirmation", "Inbox", "Light",
         "Set Inbox below 720 pt, open a message by drilling in from its list, then open the protected bulk confirmation. Do not confirm.",
         "Confirmation scope text", "Confirmation control", overlay="sheet"),
    Shot("c05", "N14: Equal destination and target ID", "Inbox", "Light",
         "Open Details and verify the identical destination and target ID are not duplicated.", "Destination", "Reader actions"),
    Shot("d01", "Settings Apps", "Settings", "Light", "Show the Apps tab, including the shortcut and app inventory.",
         "App status text", "Selected tab indicator"),
    Shot("d02", "Settings Channels", "Settings", "Light", "Show the Channels tab for the personal Hub.",
         "Personal destination text", "Channel control"),
    Shot("d03", "Settings Hubs + Hub form", "Settings", "Light",
         "Show Hubs, open Add Hub, and enter https://studio.example.com with the optional Name empty. Do not save.",
         "Hub form label", "Hub form control", overlay="sheet"),
    Shot("d04", "Update + legacy scrollbars", "Settings", "Dark",
         "Set Show scroll bars to Always in the disposable desktop account; open the Update sheet over Settings.",
         "Update version text", "Update control", overlay="sheet", legacy_scrollbars=True),
    Shot("d05", "First Signal Guide open", "Settings", "Light",
         "Open First Signal Guide from the configured app’s overflow. Leave the guide open.",
         "Guide text", "Dismiss guide icon"),
    Shot("d06", "Healthy Hubs; Mac sharing stopped", "Settings", "Light",
         "Open Hubs and keep Sharing Options collapsed. Scroll to show the stopped sharing header.",
         "Stopped status", "Sharing Options chevron"),
    Shot("d07", "Healthy Hubs; Mac sharing running", "Settings", "Dark",
         "Open Hubs and show the running listener with the address picker, MCP URL and Copy Invite.",
         "MCP URL text", "Address picker indicator"),
    Shot("d08", "N11: Fitted Edit Hub", "Settings", "Light", "Open Edit Hub; check the sheet ends at its actions.",
         "Hub form label", "Hub form control", overlay="sheet"),
    Shot("d09", "N11: Fitted Join Hub", "Settings", "Light", "Open Join Hub with no invite reviewed; check the fitted footer.",
         "Join guidance", "Review clipboard control", overlay="sheet"),
    Shot("d10", "N13: Read-only delivery mode + service controls", "Settings", "Light",
         "Show Channels with a paused Inbox, Link and Replace Credentials, and a read-only delivery summary.",
         "Read-only delivery mode", "Replace Credentials", size=(680, 740)),
    Shot("d11", "N11: Reviewed Invite", "Settings", "Light",
         "Copy https://studio.example.com, open Join Hub and review the clipboard. Leave the reviewed Invite open.",
         "Invite endpoint", "Prompt Guard indicator", overlay="sheet"),
    Shot("d12", "N11: Passive update failure", "Settings", "Light",
         "Reopen Software Update on a passive failure with a known release. Verify Check for Updates and install recovery.",
         "Unspecified update failure", "Download Manually link", overlay="sheet", control_kind="normal_text"),
    Shot("d13", "N11: Update check failure", "Settings", "Light",
         "Open Software Update and check for updates. Wait for the refusal; verify Check Again and no install recovery.",
         "Update check diagnostic", "Check Again label", overlay="sheet", control_kind="normal_text"),
    Shot("d14", "N11: Update install failure", "Settings", "Dark",
         "Open Software Update and request installation. Wait for the refusal; verify Retry Install and Download Manually.",
         "Update install diagnostic", "Download Manually link", overlay="sheet", control_kind="normal_text"),
    Shot("d15", "N13: Locked host name and Agent Management", "Settings", "Light",
         "Open Hubs and expand Agent Management. Verify the Host Name and Policy are plain read-only facts.",
         "Environment override text", "Agent Management chevron"),
    Shot("d16", "N13: Environment-managed Delivery Mode in credentials editor", "Settings", "Light",
         "Open Human Channels and click Replace Credentials on the ready service. Verify Delivery Mode is read-only; do not save.",
         "Environment-managed Delivery Mode", "Cancel label", size=(680, 680), control_kind="normal_text"),
)


OPTION_C = tuple(
    Shot(f"{key}-{appearance.lower()}", label, surface, appearance, "", text, control,
         size=size, control_kind=kind, scenario=key)
    for key, label, surface, size, text, control, kind in (
        ("a09", "Calm fleet", "Popover", (360, 425), "Folded device name", "Device options", "ui_component"),
        ("a10", "Fleet needs you", "Popover", (360, 560), "Needs You", "Approve Once label", "normal_text"),
        ("a11", "Duplicate titles, icon-only Copy and zero-session device", "Popover", (360, 620), "Spare Laptop", "Copy icon", "ui_component"),
        ("a12", "Session fallback and unresolved approval", "Popover", (360, 560), "Session fallback", "Review label", "normal_text"),
        ("b08", "Directory + Inspector", "Directory", (760, 510), "Listen Mode label", "Copy Address label", "normal_text"),
        ("b09", "Pinned while browsing", "Directory", (760, 510), "Draft target label", "Send label", "normal_text"),
        ("b10", "Filtered zero results", "Directory", (760, 510), "No Results in This View", "Reset Filters label", "normal_text"),
        ("b11", "Empty inventory", "Directory", (760, 510), "No Sessions or People", "Set Up Agent Apps label", "normal_text"),
        ("c06", "Approval + Markdown", "Inbox", (840, 590), "Untrusted note", "Approve Once label", "normal_text"),
        ("c07", "Held message + Reply", "Inbox", (840, 590), "Pagination", "Held pill label", "normal_text"),
        ("c08", "Single approval Review with Activity context", "Inbox", (840, 590), "Back to Activity", "In Review label", "normal_text"),
        ("c09", "Superseded approval", "Inbox", (840, 590), "Superseded outcome", "Back to Activity", "normal_text"),
        ("c10", "Approved decision", "Inbox", (840, 590), "Approved outcome", "Back to Activity", "normal_text"),
        ("outbound-sent", "Sent", "Inbox", (840, 590), "Selected Sent", "Follow Up label", "normal_text"),
        ("outbound-follow-up", "Follow Up draft", "Inbox", (840, 590), "Follow Up draft text", "Send label", "normal_text"),
        ("d17", "Agent Apps, shortcut and neutral uninstalled app", "Settings", (800, 600), "Selected sidebar tab", "Repair label", "normal_text"),
        ("d18", "Human Channels", "Settings", (800, 600), "Destination handle", "Connected label", "normal_text"),
        ("d19", "Hubs & Network", "Settings", (800, 600), "Sharing Options label", "Stopped pill label", "normal_text"),
        ("d20", "Manage Hub", "Settings", (480, 0), "OIDC guidance", "Manual override label", "normal_text"),
        ("d21", "Check for Updates", "Settings", (460, 0), "Installed version", "Install label", "normal_text"),
        ("d22", "Unpaired account", "Settings", (800, 660), "Not Paired label", "Pair Account…", "normal_text"),
        ("d23", "Gateway credentials", "Settings", (680, 680), "Editing label", "Save Gateway Token", "normal_text"),
        ("d24", "Agent app artwork and availability", "Settings", (800, 720), "Claude Code", "Experimental", "normal_text"),
        ("d25", "Add Hub with reviewed invite", "Settings", (480, 0), "Invite or Hub URL", "Add Hub label", "normal_text"),
        ("d26", "Add Hub with Trust All", "Settings", (480, 0), "Trust All helper", "Trust All label", "normal_text"),
        ("a18", "Available on This Mac expanded", "Popover", (360, 0), "Reload instruction", "Copy reload command icon", "ui_component"),
        ("c11", "Inbox with selected Hub and focused search", "Inbox", (840, 590), "Selected Hub label", "Inbox search focus ring", "ui_component"),
        ("d27", "Settings with focused This Mac Host Name", "Settings", (800, 600), "This Mac Host Name label", "Host Name focus ring", "ui_component"),
        ("guide", "How Cito Works…", "Settings", (520, 0), "Guide title", "Done label", "normal_text"),
        ("help", "Search Directory help", "Directory", (260, 0), "Help title", "Keyboard guidance", "normal_text"),
    ) for appearance in ("Dark", "Light")
)


DEVICE_NAMING_SHOTS = tuple(
    Shot(f"{slug}-{appearance.lower()}", label, surface, appearance, "", "", "", size=size, scenario=key)
    for key, slug, label, surface, size in (
        ("a13", "rename-this-mac", "Rename This Mac", "Popover", (360, 410)),
        ("a14", "rename-folded-device", "Rename folded device", "Popover", (360, 410)),
        ("a15", "rename-zero-session-device", "Rename zero-session device", "Popover", (360, 410)),
        ("a16", "rename-error", "Failed rename, draft retained", "Popover", (360, 410)),
        ("b12", "directory-renamed-device", "Directory / Quick Search", "Directory", (760, 510)),
        ("b13", "directory-selected-renamed-device", "Directory / Selected renamed device", "Directory", (760, 510)),
        ("i01", "app-and-status-icons", "App and status artwork", "Artwork", (520, 170)),
        ("i02", "status-strip-20pt", "20 pt status strip", "Artwork", (204, 32)),
    ) for appearance in ("Light", "Dark")
)


LEGACY_DEVICE_MENU = Shot("older-hub-device-menu-light", "Older Hub device options", "Popover", "Light",
                          "Capture the open native menu on an isolated fixture window.", "", "", size=(360, 0), scenario="a17")


OPTION_C_CHECKS = {
    "a09": dict.fromkeys(("Folded Auto track", "Folded Auto thumb"), "ui_component"),
    "b08": {"All Hubs label": "normal_text"},
    "c08": {"Selected For Me": "normal_text"},
    "c09": {"Selected Unread": "normal_text"},
    "c10": {"Selected All": "normal_text"},
    "c06": {"Deny label": "normal_text", "Approve & Trust label": "normal_text", "Selected unread dot": "ui_component",
            "Urgent badge text": "normal_text", "Urgent badge border": "ui_component",
            "Held reason": "normal_text", "View Details border": "ui_component"},
    "outbound-sent": {"Search border": "ui_component"},
    "d17": {**dict.fromkeys(("Login checkbox outline", "Sidebar attention mark"), "ui_component"),
            "Global Search Shortcut": "normal_text", "Optional Agent": "normal_text"},
    "d18": {**dict.fromkeys(("Login checkbox fill", "Login checkmark", "Sidebar healthy mark", "Auto-mark checkbox outline"), "ui_component"), "Visibility label": "normal_text"},
    "d19": dict.fromkeys(("Sharing switch track", "Sharing switch thumb", "This Mac Host Name border"), "ui_component"),
    "d20": {"Save Hub": "normal_text", "Warn Agents (Default)": "normal_text", "Hub URL border": "ui_component"},
    "d25": {"Invite field border": "ui_component", "Warn Agents helper": "normal_text"},
    "a18": {"Restart instruction": "normal_text"},
    "c11": {"Inbox search text": "normal_text"},
    "d27": {"Host Name value": "normal_text"},
    "d21": {"Release Notes link": "normal_text"},
    "d23": {"Preserve secret instruction": "normal_text", "Bot Token label": "normal_text"},
}

# Reviewed 2× pixel pairs for the Option C backing stores, in the named check order.
# Each pair is sampled on the indicated control or glyph, not on the contact sheet.
OPTION_C_PAIRS = {
    "a09-dark": [((129, 408), (76, 418)), ((641, 416), (625, 418)), ((560, 413), (545, 413)), ((599, 413), (560, 413))],
    "a09-light": [((129, 408), (76, 418)), ((641, 416), (625, 418)), ((560, 413), (545, 413)), ((599, 413), (560, 413))],
    "a10-dark": [((86, 213), (77, 219)), ((489, 353), (459, 367))],
    "a10-light": [((87, 213), (77, 219)), ((489, 353), (459, 367))],
    "a11-dark": [((130, 610), (74, 615)), ((586, 359), (575, 360))],
    "a11-light": [((131, 610), (74, 615)), ((586, 359), (575, 360))],
    "a12-dark": [((118, 586), (91, 590)), ((591, 375), (550, 379))],
    "a12-light": [((118, 586), (91, 590)), ((591, 375), (550, 379))],
    "b08-dark": [((855, 656), (832, 656)), ((1285, 344), (1263, 338)), ((382, 125), (364, 132))],
    "b08-light": [((855, 657), (832, 656)), ((1285, 332), (1263, 338)), ((382, 125), (364, 132))],
    "b09-dark": [((1361, 775), (1355, 782)), ((1372, 967), (1366, 960))],
    "b09-light": [((1361, 775), (1355, 782)), ((1371, 967), (1366, 960))],
    "b10-dark": [((287, 323), (189, 327)), ((367, 435), (310, 439))],
    "b10-light": [((287, 324), (189, 327)), ((367, 435), (310, 439))],
    "b11-dark": [((290, 328), (189, 334)), ((370, 467), (310, 471))],
    "b11-light": [((290, 328), (189, 334)), ((370, 468), (310, 471))],
    "c06-dark": [((815, 320), (698, 312)), ((1460, 530), (1418, 534)), ((657, 526), (647, 534)),
                 ((1190, 526), (1160, 534)), ((79, 118), (88, 118)), ((1064, 244), (1012, 251)),
                 ((1110, 230), (1110, 227)), ((706, 832), (668, 842)), ((1510, 851), (1510, 855))],
    "c06-light": [((708, 321), (698, 312)), ((1486, 528), (1418, 534)), ((657, 526), (647, 534)),
                  ((1190, 526), (1160, 534)), ((79, 118), (88, 118)), ((1064, 244), (1012, 251)),
                  ((1110, 230), (1110, 227)), ((706, 832), (668, 842)), ((1510, 851), (1510, 855))],
    "c07-dark": [((15, 1144), (0, 1130)), ((140, 232), (86, 226))],
    "c07-light": [((55, 1144), (0, 1130)), ((140, 232), (86, 226))],
    "c08-dark": [((671, 110), (623, 115)), ((796, 304), (783, 307)), ((38, 32), (30, 38))],
    "c08-light": [((671, 110), (623, 115)), ((796, 305), (783, 307)), ((38, 32), (30, 38))],
    "c09-dark": [((1022, 249), (998, 253)), ((671, 110), (623, 115)), ((157, 44), (145, 38))],
    "c09-light": [((1022, 250), (998, 253)), ((671, 110), (623, 115)), ((157, 44), (145, 38))],
    "c10-dark": [((1001, 264), (1107, 260)), ((671, 110), (623, 115)), ((300, 29), (273, 38))],
    "c10-light": [((1001, 264), (1107, 260)), ((671, 110), (623, 115)), ((300, 29), (273, 38))],
    "outbound-sent-dark": [((275, 30), (265, 39)), ((1512, 332), (1475, 322)), ((1000, 17), (1000, 14))],
    "outbound-sent-light": [((275, 30), (265, 39)), ((1527, 336), (1475, 322)), ((1000, 17), (1000, 14))],
    "outbound-follow-up-dark": [((648, 1029), (623, 1040)), ((1529, 1128), (1513, 1137))],
    "outbound-follow-up-light": [((637, 1030), (623, 1040)), ((1531, 1127), (1513, 1137))],
    "d17-dark": [((47, 52), (33, 41)), ((1380, 267), (1364, 276)), ((24, 1096), (18, 1096)), ((316, 53), (302, 56)),
                 ((441, 916), (425, 927)), ((497, 461), (483, 472))],
    "d17-light": [((47, 52), (33, 41)), ((1380, 267), (1364, 276)), ((24, 1096), (18, 1096)), ((316, 53), (302, 56)),
                  ((455, 916), (425, 927)), ((538, 461), (483, 472))],
    "d18-dark": [((492, 680), (483, 684)), ((1192, 667), (1182, 669)), ((33, 1093), (16, 1098)), ((43, 1093), (29, 1093)),
                 ((319, 128), (301, 128)), ((449, 308), (449, 306)), ((1124, 216), (1117, 225))],
    "d18-light": [((492, 681), (483, 684)), ((1192, 668), (1182, 669)), ((33, 1093), (16, 1098)), ((43, 1093), (29, 1093)),
                  ((319, 128), (301, 128)), ((449, 308), (449, 306)), ((1124, 216), (1117, 225))],
    "d19-dark": [((474, 644), (462, 653)), ((1353, 590), (1342, 598)), ((1530, 598), (1541, 598)), ((1489, 598), (1530, 598)),
                 ((1200, 448), (1200, 446))],
    "d19-light": [((475, 644), (462, 653)), ((1351, 591), (1342, 598)), ((1530, 598), (1541, 598)), ((1489, 598), (1530, 598)),
                  ((1200, 448), (1200, 446))],
    "d20-dark": [((52, 762), (19, 760)), ((94, 840), (53, 838)), ((795, 925), (780, 930)), ((412, 317), (370, 306)),
                 ((500, 157), (500, 153))],
    "d20-light": [((52, 762), (19, 760)), ((94, 840), (53, 838)), ((816, 934), (780, 930)), ((412, 317), (370, 306)),
                  ((500, 157), (500, 153))],
    "d21-dark": [((187, 149), (141, 145)), ((710, 427), (647, 424)), ((81, 293), (51, 289))],
    "d21-light": [((188, 149), (141, 145)), ((710, 427), (647, 424)), ((81, 293), (51, 289))],
    "d22-dark": [((1105, 462), (1098, 471)), ((1286, 468), (1259, 471))],
    "d22-light": [((1105, 462), (1098, 471)), ((1276, 461), (1259, 471))],
    "d23-dark": [((1192, 770), (1181, 770)), ((1021, 1080), (1000, 1086)), ((66, 952), (73, 945)), ((67, 850), (73, 845))],
    "d23-light": [((1192, 770), (1181, 770)), ((1021, 1080), (1000, 1086)), ((66, 952), (73, 945)), ((67, 850), (73, 845))],
    "d24-dark": [((493, 650), (481, 654)), ((691, 654), (651, 655))],
    "d24-light": [((493, 650), (481, 654)), ((692, 655), (651, 655))],
    "d25-dark": [((64, 97), (18, 106)), ((815, 893), (792, 893)), ((500, 138), (500, 135)), ((35, 625), (48, 620))],
    "d25-light": [((64, 97), (18, 106)), ((818, 903), (792, 893)), ((500, 138), (500, 135)), ((35, 625), (48, 620))],
    "d26-dark": [((65, 624), (48, 620)), ((463, 577), (480, 580))],
    "d26-light": [((32, 625), (48, 620)), ((464, 577), (480, 580))],
    "a18-dark": [((309, 634), (450, 663)), ((619, 628), (639, 631)), ((239, 577), (550, 585))],
    "a18-light": [((309, 635), (450, 663)), ((619, 628), (639, 631)), ((112, 578), (550, 585))],
    "c11-dark": [((520, 30), (523, 29)), ((800, 17), (800, 12)), ((679, 30), (749, 27))],
    "c11-light": [((520, 30), (523, 29)), ((800, 17), (800, 12)), ((679, 30), (749, 27))],
    "d27-dark": [((469, 462), (700, 465)), ((1200, 448), (1200, 443)), ((1065, 463), (1230, 460))],
    "d27-light": [((453, 463), (700, 465)), ((1200, 448), (1200, 443)), ((1110, 463), (1230, 460))],
    "guide-dark": [((75, 71), (30, 64)), ((926, 702), (901, 699))],
    "guide-light": [((75, 71), (30, 64)), ((927, 698), (901, 699))],
    "help-dark": [((46, 42), (21, 42)), ((44, 257), (21, 260))],
    "help-light": [((46, 42), (21, 42)), ((44, 258), (21, 260))],
}


@contextmanager
def companion(binary, scratch, shot):
    env = {key: os.environ[key] for key in ("PATH", "TMPDIR", "LANG") if key in os.environ}
    env.update(HOME=str(scratch), CITO_STATE_DIR=str(scratch / "state"))
    errors = []
    lock = threading.Lock()
    # These are process argument defaults, not persistent `defaults write` operations.
    stderr_path = scratch / "companion.stderr"
    with stderr_path.open("wb") as stderr, subprocess.Popen(
        [str(binary), "--daemon-stdio", "-AppleInterfaceStyle", shot.appearance], cwd=scratch, env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr, encoding="utf-8", bufsize=1,
    ) as process:
        def push(frame):
            with lock:
                process.stdin.write(ndjson(frame))
                process.stdin.flush()

        def serve():
            try:
                for line in process.stdout:
                    request = json.loads(line)
                    if request["op"] == "quit":
                        with lock:
                            process.stdin.close()
                        return
                    frame = response(request, time.time_ns() // 1_000_000, shot=shot.key)
                    if frame is not None:
                        push(frame)
            except (OSError, ValueError, KeyError, TypeError) as exc:
                errors.append(str(exc))

        def check():
            if errors:
                raise RuntimeError(f"Fixture transport failed: {errors[0]}")
            detail = stderr_path.read_text(errors="replace").strip()
            if process.poll() is not None or "Invalid daemon frame" in detail:
                raise RuntimeError(f"Companion exited or rejected a projection: {detail}")

        thread = threading.Thread(target=serve, name="gallery-daemon")
        thread.start()
        try:
            push(state(time.time_ns() // 1_000_000, shot=shot.key))
            yield process.pid, push, check
        finally:
            with lock:
                process.stdin.close()
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
            thread.join()


def check_active(binary, output):
    """Preauthorized desktop only. Inspect only our fixture's status item and capture only its focused Inbox."""
    import ApplicationServices as ax
    import Quartz as cg
    import re
    from screenshot_fixture import require

    require(ax.AXIsProcessTrusted() and cg.CGPreflightScreenCaptureAccess() and
            not cg.CGSessionCopyCurrentDictionary().get("CGSSessionScreenIsLocked"), "Need an unlocked, preauthorized desktop")
    require(not binary.is_relative_to(Path("/Applications/Cito.app")) and os.access(binary, os.X_OK),
            "Supply a separately built cito-ui")
    output.mkdir(parents=True, exist_ok=False)

    def value(node, field):
        return ax.AXUIElementCopyAttributeValue(node, "AX" + field, None)[1] if node else None

    def descendants(node):
        for child in value(node, "Children") or []:
            yield child
            yield from descendants(child)

    def find(root, role, name):
        return next((n for n in descendants(root) if value(n, "Role") == role and
                     (value(n, "Description") or "").startswith(name)), None)

    def wait(read, message):
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            check()
            if result := read():
                return result
            time.sleep(0.05)
        raise ValueError(message)

    def press(node):
        require(node and ax.AXUIElementPerformAction(node, "AXPress") == 0, "AXPress failed")

    measurements = []
    for appearance in ("Light", "Dark"):
        with tempfile.TemporaryDirectory(prefix="cito-active-") as tmp:
            scratch = Path(tmp)
            # AppKit can ignore -AppleInterfaceStyle Light on a dark desktop. Use a disposable Aqua bundle.
            bundle = scratch / "Gallery.app"
            ui = bundle / "Contents/MacOS/cito-ui"
            ui.parent.mkdir(parents=True)
            copy2(binary, ui)
            (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps(dict(CFBundleExecutable="cito-ui",
                CFBundleIdentifier="com.example.cito-gallery", CFBundlePackageType="APPL",
                NSRequiresAquaSystemAppearance=appearance == "Light")))
            subprocess.run(["/usr/bin/codesign", "-fs", "-", bundle], timeout=10, check=True)
            shot = Shot("a12", "Unresolved approval", "Popover", appearance, "", "", "")
            with companion(ui, scratch, shot) as (pid, _, check):
                app = ax.AXUIElementCreateApplication(pid)
                item = wait(lambda: next((n for n in descendants(value(app, "ExtrasMenuBar"))
                                          if value(n, "Role") == "AXMenuBarItem" and
                                          "1 approval pending" in (value(n, "Description") or "")), None), "No pending status item")
                # AppKit publishes the status item before its startup transition accepts presses.
                time.sleep(0.5)
                press(item)
                review = wait(lambda: find(item, "AXButton", "Review"), "Missing unresolved Review")
                # Limit the scan to this popover. Other windows may legitimately expose Technical Details.
                menu = [{k: str(value(n, k) or "") for k in ("Role", "Title", "Description", "Value", "Help")}
                        for n in descendants(item)]
                labels = [(n["Value"], n["Help"]) for n in menu if n["Role"] == "AXStaticText"]
                title = "Pi session #a31f"
                uuid = re.compile(r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}", re.I)
                require((title, title) in labels and ("personal", "personal") in labels and
                        any(text.startswith("Stop a session listener") for text, _ in labels) and
                        not any(s == "Pi" or uuid.search(s) for n in menu for s in n.values()) and
                        not find(item, "AXButton", "Approve Once"), f"Incorrect Menu summary: {labels}")
                (output / f"menu-{appearance.lower()}.json").write_text(json.dumps(menu, indent=2) + "\n")
                press(review)
                inbox = wait(lambda: value(app, "FocusedWindow"), "No focused Inbox")
                require(value(inbox, "Title") == "Inbox", "Wrong focused window")
                for key, label in (("c08", "For Me"), ("c09", "Unread"), ("c10", "All")):
                    if key != "c08":
                        press(find(inbox, "AXRadioButton", label))
                    wait(lambda: value(find(inbox, "AXRadioButton", label), "Selected"), f"No selected {label} radio button")
                    # AX selection lands before the opening animation and focus ring finish compositing.
                    time.sleep(0.35)
                    require(value(app, "Frontmost") and value(app, "FocusedWindow") == inbox, "Inbox is not active")
                    windows = cg.CGWindowListCopyWindowInfo(cg.kCGWindowListOptionOnScreenOnly, cg.kCGNullWindowID)
                    window, = [w for w in windows if w["kCGWindowOwnerPID"] == pid and w.get("kCGWindowName") == "Inbox"]
                    name = f"{key}-{appearance.lower()}"
                    path = output / f"{name}.png"
                    subprocess.run(["/usr/sbin/screencapture", "-x", "-o", f"-l{window['kCGWindowNumber']}", path],
                                   check=True, timeout=10)
                    image = png_srgb(path)
                    require(image.width == 1680 and 1180 <= image.height <= 1260, "Expected 840×590 pt content at 2×")
                    fg, bg = [image.getpixel((x, y + image.height - 1180))[:3] for x, y in OPTION_C_PAIRS[name][-1]]
                    measured = ratio(fg, bg)
                    require((bg[0] < 128) == (appearance == "Dark") and fg[2] > fg[0] and measured >= 4.5,
                            f"{name} {label} failed: {fg} on {bg} at {measured:.2f}:1")
                    measurements.append(dict(shot=name, selected=label, foreground=fg, background=bg, ratio=round(measured, 4)))
    (output / "active-contrast.json").write_text(json.dumps(measurements, indent=2) + "\n")
    print(f"Verified Menu AX Help, unresolved Review, and {len(measurements)} selected WindowServer segments: {output}")


def snapshot(helper, pid):
    result = subprocess.run([str(helper), str(pid)], capture_output=True, text=True, timeout=10)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or f"WindowServer probe exited {result.returncode}")
    return json.loads(result.stdout)


def rect(value):
    (x, y), (w, h) = value
    return round(x), round(y), round(w), round(h)


def contains(outer, inner):
    x, y, w, h = outer
    a, b, c, d = inner
    return x <= a <= a + c <= x + w and y <= b <= b + d <= y + h


def union(a, b):
    x, y = min(a[0], b[0]), min(a[1], b[1])
    return x, y, max(a[0] + a[2], b[0] + b[2]) - x, max(a[1] + a[3], b[1] + b[3]) - y


def locate(shot, observation):
    windows = [(window, rect(window["bounds"])) for window in observation["windows"]]
    windows = [(window, bounds) for window, bounds in windows if bounds[2] >= 140 and bounds[3] >= 60]
    cursor = (*observation["cursor"], 0, 0)
    prefix = {"Directory": ("Directory", "Quick Search"), "Inbox": ("Inbox",),
              "Settings": ("Cito Settings", "Settings"), "Popover": ()}[shot.surface]
    if prefix:
        parents = [(window, bounds) for window, bounds in windows if window["title"].startswith(prefix)]
    else:
        parents = [(window, bounds) for window, bounds in windows if 300 <= bounds[2] <= 460]
    # The operator points at the primary surface, not at the overlay or status item.
    matches = [(window, bounds) for window, bounds in parents if contains(bounds, cursor)]
    if len(matches) != 1:
        raise ValueError(f"Point inside one visible {shot.surface} window; found {len(matches)} matching windows")
    parent, bounds = matches[0]
    if shot.size:
        w, h = shot.size
        if abs(bounds[2] - w) > 4 or not h - 4 <= bounds[3] <= h + 36:
            raise ValueError(f"Expected {w}×{h} pt (allowing a native title bar); got {bounds[2]}×{bounds[3]} pt")
    if shot.key == "c04" and bounds[2] >= 720:
        raise ValueError("Compact Inbox must be narrower than 720 pt")
    if shot.reduce_transparency != observation["reduceTransparency"]:
        raise ValueError("Reduce Transparency does not match this shot")
    if shot.legacy_scrollbars and not observation["legacyScrollbars"]:
        raise ValueError("This shot requires Show scroll bars: Always")
    area = bounds
    overlay_ids = []
    if shot.overlay:
        above = windows[:windows.index((parent, bounds))]
        for window, overlay in above:
            # Native sheets overlap their parent; a native menu may adjoin its popover.
            x, y, w, h = bounds
            overlap = (x - 24 < overlay[0] + overlay[2] and overlay[0] < x + w + 24 and
                       y - 24 < overlay[1] + overlay[3] and overlay[1] < y + h + 24)
            appropriate_layer = window["layer"] > parent["layer"] if shot.overlay == "menu" else window["layer"] == parent["layer"]
            if overlap and appropriate_layer:
                area = union(area, overlay)
                overlay_ids.append(window["id"])
        if not overlay_ids:
            raise ValueError(f"No separate WindowServer {shot.overlay} found above this window")
    if shot.backdrop is not None:
        x, y, w, h = area
        area = x, y, w, h + 16
    if not any(display["scale"] == 2 and contains(rect(display["bounds"]), area) for display in observation["displays"]):
        raise ValueError("The capture must fit entirely on one 2× Retina display")
    return parent["id"], overlay_ids, area


def take(helper, pid, shot, path):
    window, overlays, area = locate(shot, snapshot(helper, pid))
    composite = shot.surface == "Popover" or bool(overlays)
    target = "-R" + ",".join(map(str, area)) if composite else f"-l{window}"
    subprocess.run(["/usr/sbin/screencapture", "-x", "-o", "-t", "png", target, str(path)],
                   check=True, timeout=15)
    image = png_srgb(path)
    if image.size != (area[2] * 2, area[3] * 2):
        raise ValueError(f"Expected a 2× WindowServer PNG for {area[2:]} pt, got {image.size} px")
    if shot.backdrop is not None:
        expected = (shot.backdrop,) * 3 + (255,)
        if image.crop((0, image.height - 4, image.width, image.height)).getcolors() != [(image.width * 4, expected)]:
            raise ValueError("The compositor crop does not have the required pure-color backdrop below the popover")
    return dict(window_id=window, overlay_ids=overlays, size_points=area[2:], size_pixels=image.size)


def contact_sheet(output, shots, *, offscreen=False):
    from PIL import Image, ImageDraw, ImageFont

    cell_w, cell_h, gutter, caption = 440, 325, 12, 26
    rows = (len(shots) + int(offscreen) + 3) // 4
    sheet = Image.new("RGB", (cell_w * 4, cell_h * rows), "#17191d")
    draw = ImageDraw.Draw(sheet)
    font = ImageFont.load_default(size=15)
    for i, shot in enumerate(shots):
        image = png_srgb(output / f"{shot.key}.png")
        image.thumbnail((cell_w - 2 * gutter, cell_h - caption - gutter), Image.Resampling.LANCZOS)
        x, y = (i % 4) * cell_w, (i // 4) * cell_h
        sheet.paste(image, (x + (cell_w - image.width) // 2, y + gutter), image)
        label = f"{shot.label} · {shot.appearance}"
        if draw.textlength(label, font=font) > cell_w - 2 * gutter:
            while draw.textlength(label + "…", font=font) > cell_w - 2 * gutter:
                label = label[:-1]
            label += "…"
        draw.text((x + gutter, y + cell_h - caption + 5), label, font=font, fill="white")
    if offscreen:
        x, y = (len(shots) % 4) * cell_w + gutter, (rows - 1) * cell_h + gutter
        draw.text((x, y), "AppKit backing-store renders", font=font, fill="white")
        backing_note = "Older-Hub menu: WindowServer" if LEGACY_DEVICE_MENU in shots else "Not live desktop captures"
        draw.text((x, y + 22), backing_note, font=font, fill="white")
    sheet.save(output / "contact-sheet.png")


def prepare_output(output, shots=SHOTS):
    if any((output / name).exists() or (output / name).is_symlink() for name in
           [*(f"{shot.key}.png" for shot in shots), *(f"{shot.key}-status.png" for shot in shots if shot.scenario in {"a09", "a10"}),
            "contact-sheet.png", "capture-manifest.json",
            "contrast-samples.json", "contrast-report.json"]):
        raise ValueError("Output directory contains gallery files; choose a clean --output-dir")
    output.mkdir(parents=True, exist_ok=True)


def write_reports(output, evidence, shots=SHOTS, *, offscreen=False):
    contact_sheet(output, shots, offscreen=offscreen)
    (output / "capture-manifest.json").write_text(json.dumps(evidence, indent=2) + "\n")
    def checks(shot):
        if offscreen and shot.scenario in ONBOARDING_PAIRS:
            pairs = {label: variants[shot.appearance == "Light"]
                     for label, variants in ONBOARDING_PAIRS[shot.scenario].items()}
        elif offscreen and shot.scenario:
            pairs = dict(zip(shot.checks, OPTION_C_PAIRS.get(shot.key, [])))
        else:
            pairs = BACKING_STORE_PAIRS.get(shot.key, {}) if offscreen else {}
        for label, kind in shot.checks.items():
            foreground, background = pairs.get(label, (None, None))
            yield dict(label=label, kind=kind, foreground=list(foreground) if foreground is not None else None,
                       background=list(background) if background is not None else None)

    annotations = {shot.key: dict(sha256=evidence[shot.key]["sha256"], size_pixels=evidence[shot.key]["size_pixels"],
                                  checks=list(checks(shot))) for shot in shots}
    (output / "contrast-samples.json").write_text(json.dumps(annotations, indent=2) + "\n")
    return audit_gallery(output, shots, annotations)


def audit_gallery(directory, shots, annotations, *, output=None):
    passed = audit(directory, shots, annotations, output=output)
    if shots not in (ONBOARDING_SHOTS, OPTION_C):
        return passed
    path = (directory if output is None else output) / "contrast-report.json"
    report = json.loads(path.read_text())
    for entry in report["shots"]:
        if shots == ONBOARDING_SHOTS:
            checks = entry["measurements"]
            text_pixels = {tuple(check["foreground"]) for check in checks if check["kind"] != "ui_component"}
            for check in checks:
                if check["kind"] == "ui_component" and tuple(check["foreground"]) in text_pixels:
                    entry["passed"] = report["passed"] = False
                    entry["errors"].append(f"{check['label']} must not reuse a text foreground pixel")
            continue
        measurements = {check["label"]: check for check in entry["measurements"]}
        for label in ("Inbox search focus ring", "Host Name focus ring"):
            if label in measurements:
                red, green, blue = measurements[label]["foreground_srgb"]
                if not red < green < blue:
                    entry["passed"] = report["passed"] = False
                    entry["errors"].append(f"{label} must be cobalt, not the resting field outline")
        if not entry["shot"].startswith("c06-"):
            continue
        labels = ("Deny label", "Approve & Trust label", "Approve Once label")
        if not all(label in measurements for label in labels):
            continue  # The base audit already rejects missing or invalid pairs.
        deny, trust, once = (measurements[label] for label in labels)
        dx, dy = deny["foreground"]
        tx, ty = trust["foreground"]
        ox, oy = once["foreground"]
        red = deny["foreground_srgb"]
        blue = once["background_srgb"]
        if not (tx - dx > ox - tx > 0 and max(dy, ty, oy) - min(dy, ty, oy) <= 4 and
                deny["background_srgb"] == trust["background_srgb"] != blue and
                red[0] > max(red[1:]) and blue[2] > max(blue[:2])):
            entry["passed"] = report["passed"] = False
            entry["errors"].append("Approval actions must be left-separated Deny, unfilled Trust, and sole cobalt Approve Once")
    if not report["passed"]:
        path.write_text(json.dumps(report, indent=2) + "\n")
    return report["passed"]


def audit_controls(directory):
    annotations = {}
    for shot in CONTROLS:
        pairs = BACKING_STORE_PAIRS[shot.key]
        checks = [dict(label=label, kind=kind, foreground=pairs[label][0], background=pairs[label][1])
                  for label, kind in shot.checks.items()]
        annotations[shot.key] = dict(sha256=digest(directory / f"{shot.key}.png"), checks=checks)
    (directory / "contrast-samples.json").write_text(json.dumps(annotations, indent=2) + "\n")
    audit(directory, CONTROLS, annotations)


OUTBOUND_SHOTS = tuple(
    Shot(f"{name}-{appearance.lower()}-{width}", name.replace("-", " ").title(), "Inbox", appearance,
         "", "Activity text", "Activity control", size=(width, 590), scenario=f"outbound-{name}")
    for name in OUTBOUND_VIEWS for appearance in ("Light", "Dark") for width in (840, 720, 719, 320)
)


ONBOARDING_CHECKS = {
    "menu-oidc-visibility": {"Share Inbox label": "normal_text"},
    "menu-empty-auto-expanded": {"Listen label": "normal_text", "Auto switch track": "ui_component"},
    ONBOARDING_APPS: {"Set Up label": "normal_text", "Start at Login checked fill": "ui_component"},
    ONBOARDING_HUB: {"Human Inbox selected label": "normal_text", "New Agent Sessions selected outline": "ui_component"},
    ONBOARDING_INBOX: {"Set Everyone label": "normal_text", "Sign In outline": "ui_component", "Sign In label": "normal_text",
                       "Send fill": "ui_component", "Send label": "normal_text"},
}

# Each sample is (foreground, adjacent background), Dark first, Light second.
# The labels identify Share Inbox, Listen and Set Up; their decorative native
# fills are not the non-text cues being tested. Measure the icon and actual
# state indicators independently, never a label against its own button fill.
ONBOARDING_PAIRS = {
    "menu-oidc-visibility": {
        "Visibility guidance": (((100, 126), (73, 125)), ((81, 127), (69, 125))),
        "Dismiss visibility guide icon": (((650, 134), (637, 134)),) * 2,
        "Share Inbox label": (((65, 212), (57, 211)), ((67, 212), (57, 211))),
    },
    "menu-empty-auto-expanded": {
        "Auto-listen guidance": (((184, 243), (47, 241)),) * 2,
        "Auto switch thumb": (((566, 123), (600, 123)),) * 2,
        "Auto switch track": (((600, 123), (620, 123)),) * 2,
        "Listen label": (((559, 446), (547, 444)), ((559, 446), (549, 439))),
    },
    ONBOARDING_APPS: {
        "Current step": (((517, 144), (509, 142)), ((519, 144), (509, 143))),
        "Current step outline": (((472, 138), (472, 132)),) * 2,
        "Start at Login checked fill": (((30, 1274), (18, 1274)),) * 2,
        "Set Up label": (((1415, 605), (1406, 603)), ((1417, 605), (1408, 602))),
    },
    ONBOARDING_HUB: {
        "Team Visibility caption": (((436, 978), (420, 978)), ((507, 978), (420, 978))),
        "Human Inbox selected outline": (((1071, 794), (1071, 790)),) * 2,
        "New Agent Sessions selected outline": (((1071, 880), (1071, 876)),) * 2,
        "Human Inbox selected label": (((1029, 808), (1019, 807)), ((1030, 808), (1019, 807))),
    },
    ONBOARDING_INBOX: {
        "Reply visibility notice": (((740, 1090), (651, 1088)), ((788, 1090), (656, 1085))),
        "Set Everyone outline": (((1554, 1092), (1554, 1088)),) * 2,
        "Set Everyone label": (((1628, 1121), (1473, 1115)), ((1628, 1120), (1473, 1115))),
        "Sign In outline": (((1580, 103), (1580, 98)),) * 2,
        "Sign In label": (((1621, 132), (1524, 124)),) * 2,
        "Send fill": (((1530, 1175), (1530, 1164)),) * 2,
        "Send label": (((1581, 1204), (1514, 1197)), ((1585, 1205), (1514, 1197))),
    },
}

ONBOARDING_SHOTS = tuple(
    Shot(f"{scenario}-{appearance.lower()}", label, surface, appearance, "", text, control, size=size, scenario=scenario)
    for scenario, label, surface, size, text, control in (
        ("menu-oidc-visibility", "Inbox visibility guide", "Popover", (360, 0), "Visibility guidance", "Dismiss visibility guide icon"),
        ("menu-empty-auto-expanded", "Auto-expanded local discovery", "Popover", (360, 0), "Auto-listen guidance", "Auto switch thumb"),
        (ONBOARDING_APPS, "Getting Started", "Settings", (800, 690), "Current step", "Current step outline"),
        (ONBOARDING_HUB, "Manage team visibility", "Settings", (860, 690), "Team Visibility caption", "Human Inbox selected outline"),
        (ONBOARDING_INBOX, "Inbox auth recovery and private reply", "Inbox", (840, 620), "Reply visibility notice", "Set Everyone outline"),
    ) for appearance in ("Dark", "Light")
)


def capture_offscreen(output, shots, *, single_shot=False, option_c=False, device_naming=False, outbound=False, onboarding=False):
    if sys.platform != "darwin":
        raise ValueError("Offscreen capture requires macOS AppKit and SwiftUI")
    if single_shot:
        output.mkdir(parents=True, exist_ok=True)
        path = output / f"{shots[0].key}.png"
        if path.exists() or path.is_symlink():
            raise ValueError(f"Refusing to overwrite {path}")
    dimensions = {"Popover": (360, 0), "Directory": (700, 510), "Inbox": (790, 590), "Settings": (680, 560)}
    site_shots = ()
    if option_c and not single_shot:
        site_shots = tuple(
            replace(next(shot for shot in shots if shot.scenario == scenario and shot.appearance == "Dark"),
                    key=f"site-assets/{name}-dark", size=size)
            for scenario, name, size in (
                ("a09", "menu", (360, 334)), ("b09", "directory", (760, 542)), ("c06", "activity", (840, 622)),
                ("d17", "settings-apps", (800, 632)), ("d18", "settings-channels", (800, 632)),
                ("d19", "settings-hubs", (800, 632)),
            )
        )
    if not single_shot:
        prepare_output(output, (*shots, *site_shots))
    if site_shots:
        (output / "site-assets").mkdir(exist_ok=True)
    shot_input = []
    from screenshot_fixture import FIXED_TIME_MS, LONG_DEVICE_NAME, RENAMED_DEVICES
    for shot in (*shots, *site_shots):
        key = shot.scenario or shot.key
        w, h = shot.size or dimensions[shot.surface]
        if key in {"d03", "d08", "d09", "d11"}:
            w, h = 480, 0
        elif key in {"d04", "d12", *UPDATE_FAILURES}:
            w, h = 460, 0
        elif key in {"a04", "a06"}:
            w, h = 360, 580
        elif key in {"d06", "d07"}:
            w, h = 680, 680
        elif key == "c01":
            w, h = 790, 725
        now = FIXED_TIME_MS
        snapshot_frame = state(now, shot=key)
        request = dict(hub="", mode="directory", harness="all", harness_mode="all", request_id="offscreen")
        if shot.surface == "Settings":
            request.update(op="open_settings", hub="work" if key == "d18" else "personal")
        else:
            request.update(op="open_directory", mode="activity" if shot.surface == "Inbox" else "directory",
                           query={"b01": "Release Review", "b10": "No matches"}.get(key, ""))
        if key in {"c09", "c10"}:
            request["filter"] = "unread" if key == "c09" else "all"
        if key == "c11":
            request.update(hub="personal", query="rollback")
        if key.startswith("outbound-"):
            name = key.removeprefix("outbound-")
            request.update(mode="activity", filter=OUTBOUND_VIEWS[name])
            if name == "empty-filtered":
                request.update(hub=LONG_ACTIVITY_HUB, query="No matching release")
            elif name == "clear-sent":
                request.update(hub="personal", query="rollback")
        shot_data = dict(key=key, filename=shot.key, width=w, height=h, dark=shot.appearance == "Dark",
                         opaque=outbound or shot.reduce_transparency or ((option_c or onboarding) and shot.surface != "Popover"),
                         state=snapshot_frame, response=response(request, now, shot=key))
        if onboarding:
            shot_data["surface"] = shot.surface
        if shot.key == "site-assets/menu-dark":
            shot_data["fold_fleet"] = True
        if shot.surface == "Artwork":
            shot_data["app_icon"] = str(ROOT / "bin/AppIcon.icns")
        if key in {"b12", "b13"}:
            shot_data["device_name"] = LONG_DEVICE_NAME if key == "b13" else RENAMED_DEVICES["device-west"]
        if key == "a16":
            shot_data["interaction"] = response(dict(op="set_device_host_name", request_id="offscreen"), now, shot=key)
        if key == "b10":
            shot_data["interaction"] = response(dict(request, op="query_directory", query=""), now, shot=key)
        elif key in {"d11", "d25", "d26"}:
            invite = INVITE_URL if key == "d11" else REVIEWED_INVITE
            shot_data["invite_url"] = invite
            shot_data["interaction"] = response(dict(op="paste_hub_invite", parse_only=True, invite=invite), now, shot=key)
        elif key in UPDATE_FAILURES:
            shot_data["interaction"] = response(dict(op=UPDATE_FAILURES[key], request_id="offscreen"), now, shot=key)
        shot_input.append(shot_data)
    with tempfile.TemporaryDirectory(prefix="cito-gallery-") as tmp:
        scratch = Path(tmp)
        binary = scratch / "offscreen-gallery"
        sources = sorted(p for p in (ROOT / "src/macos").glob("*.swift") if p.name != "main.swift")
        subprocess.run(["/usr/bin/swiftc", "-O", "-warnings-as-errors", "-target", "arm64-apple-macos13.0", *sources,
                        ROOT / "tools/offscreen_gallery.swift", "-o", binary], check=True, timeout=180)
        subprocess.run([binary, output, *(["--single-shot"] if single_shot else [])],
                       input=json.dumps(shot_input), text=True, cwd=scratch,
                       env={"HOME": tmp, "CITO_STATE_DIR": str(scratch / "state")}, check=True, timeout=120 if outbound else 30)
    exceptions = {"a01": "Flat white surround; desktop compositing unproven.",
                  "a02": "Flat black surround; desktop compositing unproven.",
                  "a03": "Flat black surround; desktop compositing unproven.",
                  "a05": "Base popover only; a tracking NSMenu is not in the view backing store.",
                  "b01": "Search results only; activation, shortcut and input unproven.",
                  "b05": "Opaque AppKit host; the system Reduce Transparency setting was not changed.",
                  "c04": "Native alert content only; attachment to the compact Inbox unproven.",
                  "d03": "Hub editor content with a valid URL and synthetic name preview; sheet attachment unproven.",
                  "d04": "Update content only; sheet attachment and legacy scrollbar setting unproven.",
                  "c05": "Reader Details shown directly; opening its native tracking menu is unproven.",
                  "d08": "Edit Hub content only; sheet attachment unproven.",
                  "d09": "Join Hub before clipboard review; sheet attachment unproven.",
                  "d11": "Matched non-mutating invite review; clipboard and sheet attachment unproven.",
                  "d12": "Passive failure; native sheet attachment unproven.",
                  "d13": "Matched check refusal; native sheet attachment unproven.",
                  "d14": "Matched install refusal; native sheet attachment unproven.",
                  "d15": "Disclosed read-only policy and environment-locked Host Name; native input unproven.",
                  "d16": "Opened the production credentials editor in-process; Save and live environment configuration not exercised."}
    evidence = {}
    from PIL import Image
    for shot in (*shots, *site_shots):
        path = output / f"{shot.key}.png"
        image = png_srgb(path)
        if shot.backdrop is not None or shot.key == "c04":
            # Display transparent native backing-store pixels on a flat surround.
            # No desktop pixels are captured or inferred.
            gray = shot.backdrop if shot.backdrop is not None else 241
            canvas = Image.new("RGBA", (image.width, image.height + (32 if shot.backdrop is not None else 0)),
                               (gray, gray, gray, 255))
            canvas.alpha_composite(image)
            canvas.save(path)
            image = canvas
        if shot == LEGACY_DEVICE_MENU:
            # The isolated WindowServer window tree has a transparent surround.
            canvas = Image.new("RGBA", image.size, "#E9E7E2")
            canvas.alpha_composite(image)
            canvas.save(path)
            image = canvas
        w, h = image.size
        if not w or not h or w % 2 or h % 2:
            raise ValueError(f"Invalid 2x bitmap dimensions for {shot.key}")
        if outbound and shot.size:
            width, height = shot.size
            if h != height * 2 or (w != width * 2 and not (shot.scenario.startswith("outbound-clear-") and w > width * 2)):
                raise ValueError(f"Unexpected Activity viewport for {shot.key}: {w // 2}×{h // 2} pt")
        if onboarding and shot.size:
            width, height = shot.size
            if w != 2 * width or (h != 2 * height if height else not 140 <= h // 2 <= 600):
                raise ValueError(f"Unexpected onboarding viewport for {shot.key}: {w // 2}×{h // 2} pt")
        if (option_c or device_naming) and shot.size and shot != LEGACY_DEVICE_MENU:
            width, height = shot.size
            min_height = 100 if shot.scenario == "help" else 140
            max_fitted_height = 640 if shot.scenario == "a18" else 560 if shot.scenario in {"d20", "d25", "d26"} else 410
            if w != 2 * width or (height and h != 2 * height) or (not height and not min_height <= h // 2 < max_fitted_height):
                raise ValueError(f"Unexpected Option C viewport for {shot.key}: {w // 2}×{h // 2} pt")
        if shot.key == "site-assets/menu-dark":
            # Preserve the website's existing transparent surround without resizing native content.
            canvas = Image.new("RGBA", (w + 52, h))
            canvas.alpha_composite(image, (26, 0))
            canvas.save(path)
            w, h = canvas.size
        evidence[shot.key] = dict(label=shot.label, appearance=shot.appearance, source="AppKit backing store (not live capture)",
                                  notes=("Production recovery action triggered in-process after capture; no desktop input."
                                         if shot.scenario in {"b10", "b11"} else
                                         "Fixture state only; window attachment, input and tracking are not exercised."
                                         if option_c or device_naming or onboarding else exceptions.get(shot.key)),
                                  size_points=[w // 2, h // 2], size_pixels=[w, h], sha256=digest(path))
        if shot.scenario in {"c11", "d27"}:
            evidence[shot.key]["notes"] = "Focused the production AppKit field editor in the backing window; no global input."
        if outbound:
            evidence[shot.key].update(viewport_points=list(shot.size), notes=(
                "Native alert backing store composited with the Inbox; sheet attachment untested."
                if shot.scenario.startswith("outbound-clear-") else
                "Reader disclosure rendered directly; native menu tracking untested."
                if shot.scenario == "outbound-details" else "Isolated fixture state; no desktop interaction."))
        if shot == LEGACY_DEVICE_MENU:
            evidence[shot.key].update(source="WindowServer native tracking menu (isolated fixture)",
                                      notes="Production device options menu on a flat surround; no Rename Device action on the older Hub.")
    if single_shot:
        print(f"Rendered {output / (shots[0].key + '.png')} ({w}×{h}); no gallery reports changed.")
        return
    if device_naming or outbound:
        if not outbound:
            contact_sheet(output, shots, offscreen=True)
        (output / "capture-manifest.json").write_text(json.dumps(evidence, indent=2) + "\n")
        print(f"Captured {len(shots)} 2x images in {output}; see the manifest for each capture source.")
        return
    passed = write_reports(output, evidence, shots, offscreen=True)
    if (option_c or onboarding) and not passed:
        report_path = output / "contrast-report.json"
        report = json.loads(report_path.read_text())
        for entry in report["shots"]:
            for check in entry["measurements"]:
                if not check["passed"]:
                    print(f"{entry['shot']}: {check['label']} at {check['foreground']}: "
                          f"{check['ratio']:.4f}:1 (minimum {check['required']:.1f}:1)", file=sys.stderr)
            for error in entry["errors"]:
                print(f"{entry['shot']}: {error}", file=sys.stderr)
        raise ValueError(f"Contrast failed: {report_path}")
    if not (option_c or onboarding):
        audit_controls(output / "controls")
    print(f"Rendered {len(shots)} 2x backing-store images in {output}. See the manifest for live-only gaps.")


def capture(args, output):
    if sys.platform != "darwin" or not sys.stdin.isatty():
        raise ValueError("Live capture requires an interactive macOS Retina desktop")
    binary = args.ui_binary.resolve(strict=True)
    if binary.is_relative_to(Path("/Applications/Cito.app")) or not binary.is_file() or not os.access(binary, os.X_OK):
        raise ValueError("Use a separately built executable, not /Applications/Cito.app")
    prepare_output(output)
    evidence = {}
    with tempfile.TemporaryDirectory(prefix="cito-gallery-") as tmp:
        scratch = Path(tmp)
        helper = scratch / "window-snapshot"
        subprocess.run(["/usr/bin/swiftc", str(ROOT / "tools/window_snapshot.swift"), "-o", str(helper)],
                       check=True, timeout=90)
        snapshot(helper, 0)  # Fail before starting the companion if screen recording isn't authorized.
        for shot in SHOTS:
            print(f"\n{shot.key.upper()} — {shot.label} ({shot.appearance}; {shot.surface})")
            print(shot.instructions)
            input("Prepare this desktop setting, then press Return to start the fixture companion. ")
            path = scratch / "capture.png"
            with companion(binary, scratch, shot) as (pid, push, check):
                while True:
                    input(f"Press Return for a {args.delay:g}s countdown, then foreground the target and point inside its main window. ")
                    if shot.urgent:
                        push(state(time.time_ns() // 1_000_000, shot=shot.key))
                    time.sleep(args.delay)
                    check()
                    try:
                        result = take(helper, pid, shot, path)
                    except (ValueError, subprocess.CalledProcessError) as exc:
                        print(f"Capture not accepted: {exc}", file=sys.stderr)
                        continue
                    candidate = output / f"{shot.key}.png"
                    copyfile(path, candidate)
                    path.unlink()
                    print(candidate)
                    if input("Inspect the PNG for the stated scenario, appearance, privacy and legibility. Type yes to keep it: ").strip() == "yes":
                        evidence[shot.key] = dict(result, label=shot.label, appearance=shot.appearance, sha256=digest(candidate))
                        break
                    candidate.unlink()
    write_reports(output, evidence)
    print(f"Captured {len(SHOTS)} windows in {output}. Annotate contrast-samples.json and run --audit-only for contrast sign-off.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true", help="validate and print gallery cases; no desktop access")
    parser.add_argument("--validate-fixture", action="store_true", help="validate fixture NDJSON operations; no desktop access")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--active-check", action="store_true", help="PID-scoped Menu AX and active Inbox contrast; requires --ui-binary, --output-dir, preauthorized AX/Screen Recording, Pillow and PyObjC ApplicationServices + Quartz")
    modes.add_argument("--offscreen", action="store_true", help="render AppKit backing-store images without desktop interaction")
    modes.add_argument("--audit-only", action="store_true", help="read existing PNGs and run contrast measurements")
    parser.add_argument("--ui-binary", type=Path, help="path to the compiled cito-ui (required for live capture)")
    parser.add_argument("--output-dir", type=Path, default=DEFAULT_OUTPUT)
    gallery = parser.add_mutually_exclusive_group()
    gallery.add_argument("--option-c", action="store_true", help="use the paired Option C backing-store suite")
    gallery.add_argument("--device-naming", action="store_true", help="use the paired device naming and artwork backing-store suite")
    gallery.add_argument("--outbound", action="store_true", help="use the local outbound Activity key-state suite")
    gallery.add_argument("--onboarding", action="store_true", help="use the paired onboarding, visibility and recovery backing-store suite")
    parser.add_argument("--include-native-menu", action="store_true",
                        help="include the older-Hub tracking menu; requires a 2× desktop and existing Screen Recording permission")
    parser.add_argument("--shot", choices=[shot.key for shot in (*SHOTS, *OPTION_C, *DEVICE_NAMING_SHOTS, *OUTBOUND_SHOTS, *ONBOARDING_SHOTS, LEGACY_DEVICE_MENU)],
                        help="with --offscreen, add only this PNG without changing gallery reports")
    parser.add_argument("--contrast-samples", type=Path, help="reviewed --audit-only annotations beside the source PNGs")
    parser.add_argument("--delay", type=float, default=8, help="seconds to prepare after triggering a capture (1–30)")
    args = parser.parse_args()
    if (args.dry_run or args.validate_fixture) and (args.active_check or args.offscreen or args.audit_only):
        parser.error("--dry-run and --validate-fixture cannot be combined with --active-check, --offscreen or --audit-only")
    shots = (ONBOARDING_SHOTS if args.onboarding else OUTBOUND_SHOTS if args.outbound else
             DEVICE_NAMING_SHOTS if args.device_naming else OPTION_C if args.option_c else SHOTS)
    if args.include_native_menu:
        if not args.device_naming or not (args.offscreen or args.dry_run):
            parser.error("--include-native-menu requires --device-naming with --offscreen or --dry-run")
        shots = (*shots, LEGACY_DEVICE_MENU)
    if args.device_naming and not (args.offscreen or args.dry_run or args.validate_fixture):
        parser.error("--device-naming requires --offscreen, --dry-run or --validate-fixture")
    if args.option_c and not (args.offscreen or args.audit_only or args.dry_run or args.validate_fixture):
        parser.error("--option-c requires --offscreen, --audit-only or fixture validation")
    if args.outbound and not (args.offscreen or args.dry_run or args.validate_fixture):
        parser.error("--outbound requires --offscreen, --dry-run or --validate-fixture")
    if args.onboarding and not (args.offscreen or args.audit_only or args.dry_run or args.validate_fixture):
        parser.error("--onboarding requires --offscreen, --audit-only, --dry-run or --validate-fixture")
    if (args.device_naming or args.outbound or args.onboarding or (args.option_c and args.audit_only)) and args.output_dir == DEFAULT_OUTPUT and not (args.dry_run or args.validate_fixture):
        parser.error("This gallery requires an explicit --output-dir to preserve the baseline")
    if args.shot and args.shot not in {shot.key for shot in shots}:
        parser.error("--shot does not belong to the selected suite")
    if args.shot and not args.offscreen:
        parser.error("--shot requires --offscreen")
    if args.dry_run or args.validate_fixture:
        frame_count = validate()
        if len({shot.key for shot in shots}) != len(shots) or ratio((0, 0, 0), (255, 255, 255)) != 21:
            raise ValueError("Gallery coverage or contrast calculation drift")
        if args.option_c and ({shot.key for shot in shots} != OPTION_C_PAIRS.keys() or
                             any(len(shot.checks) != len(OPTION_C_PAIRS[shot.key]) for shot in shots)):
            raise ValueError("Option C checks and reviewed coordinate coverage differ")
        print(f"Validated {frame_count} NDJSON operations and {len(shots)} gallery scenarios (no desktop access).")
        if args.dry_run:
            for shot in shots:
                print(f"{shot.key.upper()} {shot.label}: {shot.instructions or shot.appearance}")
        return 0
    output = (Path(tempfile.mkdtemp(prefix="cito-option-c-")) if args.option_c and args.offscreen
              and args.output_dir == DEFAULT_OUTPUT else args.output_dir).resolve()
    site_assets = ROOT / "site/assets/screenshots"
    if args.output_dir == DEFAULT_OUTPUT and output.is_relative_to(site_assets.resolve()):
        parser.error("Default output must not resolve into the published screenshot directory")
    if not 1 <= args.delay <= 30:
        parser.error("--delay must be between 1 and 30 seconds")
    if args.audit_only:
        samples = args.contrast_samples or output / "contrast-samples.json"
        source = samples.parent
        passed = audit_gallery(source, shots, json.loads(samples.read_text()), output=output)
        controls = source / "controls"
        if not args.option_c and controls.is_dir():
            passed = audit(controls, CONTROLS, json.loads((controls / "contrast-samples.json").read_text()),
                           output=output / "controls") and passed
        print(f"Contrast {'passed' if passed else 'failed or not sampled'}: {output / 'contrast-report.json'}")
        return 0 if passed else 1
    if args.offscreen:
        selected = tuple(shot for shot in shots if not args.shot or shot.key == args.shot)
        capture_offscreen(output, selected, single_shot=bool(args.shot), option_c=args.option_c,
                          device_naming=args.device_naming, outbound=args.outbound, onboarding=args.onboarding)
        return 0
    if not args.ui_binary:
        parser.error("live capture requires --ui-binary")
    if args.active_check:
        if args.output_dir == DEFAULT_OUTPUT:
            parser.error("--active-check requires a new --output-dir")
        check_active(args.ui_binary.resolve(strict=True), output)
        return 0
    capture(args, output)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, ImportError, EOFError, subprocess.SubprocessError) as exc:
        sys.exit(f"Capture failed: {exc}")
    except KeyboardInterrupt:
        sys.exit(130)
