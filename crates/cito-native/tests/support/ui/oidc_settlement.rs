use super::settlement::{input, latest, open_settings as open};
use super::*;

const COLLAPSED_OIDC_FORM_HEIGHT: u64 = 284;
const EXPANDED_OIDC_FORM_HEIGHT: u64 = 330;

#[test]
fn selecting_a_hub_that_needs_oidc_keeps_its_drawer_open_and_disables_listen() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][1]["status"] = json!("auth_required");
    frame["hubs"][1]["auth_mode"] = json!("oidc");
    frame["hubs"][1]["can_login"] = json!(true);
    frame["available"] = json!([
        {"harness":"fixture","session_id":"open","title":"Open session","cwd":"/tmp","endpoint_pid":4242}
    ]);
    send_ui_fixture(&f, p, frame.clone());
    f.send(p, json!({"op":"test_menu_open"}));
    control(&f, p, "toggle_available");
    let initial = inspect(&f, p);
    assert!(initial.menu("drawer:work").is_null());
    assert_eq!(initial.menu("other_hub_attention:work")["enabled"], true);
    control(&f, p, "other_hub_attention:work");
    let initial = inspect_mounted(&f, p);
    assert_eq!(initial.menu("drawer:work")["hidden"], false);
    assert_eq!(initial.menu("menu_hub_picker")["selected_id"], "personal");
    assert_eq!(initial.menu("listen:fixture:open")["enabled"], true);
    assert!(nodes(&initial.menu("drawer:work")["children"])
        .iter()
        .any(|node| node["text"] == "work · Sign-in required"));

    // A slot replacement can leave the picker title and readiness unchanged.
    control(&f, p, "other_hub_attention:work");
    frame["hubs"][1]["authority_epoch"] = json!(2);
    send_ui_fixture(&f, p, frame.clone());
    pick(&f, p, "menu_hub_picker", "work");
    let selected = inspect_mounted(&f, p);
    assert_eq!(selected.menu("menu_hub_picker")["selected_id"], "work");
    assert_eq!(selected.menu("drawer:work")["hidden"], false);
    assert_eq!(selected.menu("login:work")["text"], "Sign In…");
    assert_eq!(selected.menu("listen:fixture:open")["enabled"], false);
    control(&f, p, "listen:fixture:open");
    control(&f, p, "login:work");
    inspect(&f, p);
    assert!(f.frames_for(p, "listen_session").next().is_none());
    let login = f.frames_for(p, "hub_action").next().unwrap();
    assert_eq!(login["hub"], "work");
    assert_eq!(login["action"], "login");

    frame["hubs"][1]["status"] = json!("connected");
    send_ui_fixture(&f, p, frame);
    assert_eq!(inspect(&f, p).menu("listen:fixture:open")["enabled"], true);
    control(&f, p, "listen:fixture:open");
    inspect(&f, p);
    assert_eq!(
        f.frames_for(p, "listen_session").next().unwrap()["hub"],
        "work"
    );
}

#[test]
fn oidc_hub_management_retires_the_sheet_and_policy_editor_on_account_change() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    let authority = |principal, epoch, instance| {
        json!({"hub":"work","endpoint":"https://hub.example.com","principal_id":principal,
        "auth_mode":"oidc","epoch":epoch,"instance":instance})
    };
    let alice = authority("alice", 1, "first-slot");
    let bob = authority("bob", 2, "second-slot");
    let mut project = |stamp: &Value, can_manage, support| {
        let hub = &mut cfg["hubs"][1];
        hub["url"] = stamp["endpoint"].clone();
        hub["auth_mode"] = json!("oidc");
        hub["authority_epoch"] = stamp["epoch"].clone();
        hub["principal_id"] = stamp["principal_id"].clone();
        hub["user"] = stamp["principal_id"].clone();
        hub["action_authority"] = stamp.clone();
        hub["can_manage_trust"] = json!(can_manage);
        hub["supports_remote_management"] = json!(support);
        let mut frame = state_with_settings(cfg.clone());
        frame["hubs"] = cfg["hubs"].clone();
        send_ui_fixture(&f, p, frame);
    };
    let grant_reply = |stamp: &Value, request: &Value, grants: Value| {
        f.send(p, json!({"op":"state","source_op":"session_grants","request_id":request["request_id"],
            "ok":true,"committed":false,"target":{"hub":"work"},"receipt_authority":stamp,"policy":"ask","grants":grants}));
    };
    let (edit, revoke, off) = (
        "edit_hub_policy:work",
        "revoke_hub_grants:work",
        "settings_hub_management:off",
    );
    project(&alice, true, true);
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    control(&f, p, "hub_options:work");
    let list = latest(&f, p, "session_grants");
    assert_eq!(list["expected_authority"], alice);
    grant_reply(
        &alice,
        &list,
        json!([{"grant_id":"grant-1","listener_id":"worker","kind":"native","granted_ms":10}]),
    );
    control(&f, p, revoke);
    assert!(inspect(&f, p).settings("confirmation_sheet").is_object());
    project(&bob, false, true);
    let stale = inspect(&f, p);
    assert!(stale.settings("confirmation_sheet").is_null());
    assert_eq!(stale.settings(edit)["enabled"], false);
    assert_eq!(stale.settings(revoke)["enabled"], false);
    assert_eq!(
        stale.settings("hub_management_unavailable:work")["text"],
        "Human authority is required."
    );
    control(&f, p, "confirmation_accept");
    assert_eq!(f.frames_for(p, "session_grants").count(), 1);
    project(&bob, false, false);
    assert_eq!(
        inspect(&f, p).settings("hub_management_unavailable:work")["text"],
        "Upgrade Hub to manage agents."
    );
    project(&bob, true, false); // A Hub can support management before this Mac enrolls for device control.
    let list = latest(&f, p, "session_grants");
    assert_eq!(list["expected_authority"], bob);
    grant_reply(&bob, &list, json!([]));
    let fresh = inspect(&f, p);
    assert_eq!(
        fresh.settings("hub_grant_count:work")["text"],
        "Active Trusted Managers: 0"
    );
    assert_eq!(fresh.settings("login_hub:work")["text"], "Switch Account");
    control(&f, p, edit);
    assert_eq!(inspect(&f, p).settings(off)["enabled"], true);
    control(&f, p, off);
    let write = latest(&f, p, "management_policy");
    assert_eq!(write["expected_authority"], bob);
    let carol = authority("carol", 3, "third-slot");
    project(&carol, true, true);
    f.send(p, json!({"op":"state","source_op":"management_policy","request_id":write["request_id"],"ok":true,
        "committed":true,"target":{"hub":"work"},"receipt_authority":bob,"policy":"off","trust_domain":"oidc_audience"}));
    let retired = inspect(&f, p);
    assert_eq!(retired.settings(off)["enabled"], false);
    assert!(retired.settings("settings_hub_management_track")["selected_id"].is_null());
    control(&f, p, off);
    assert_eq!(f.frames_for(p, "management_policy").count(), 1);
}

#[test]
fn payload_free_save_errors_have_only_the_form_as_their_owner() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["host_hub"]["enabled"] = json!(true);
    open(&f, p, &cfg, "hubs");
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_hub_auth:oidc");
    let initial = inspect(&f, p);
    assert_eq!(
        initial.settings("add_hub_form")["height"],
        COLLAPSED_OIDC_FORM_HEIGHT
    );
    input(&f, p, "settings_hub_name", "studio");
    input(&f, p, "settings_hub_url", "https://hub.example.com");
    control(&f, p, "submit_add_hub");
    f.send(p, json!({"op":"test_settings_scroll","offset":10000}));
    let request = latest(&f, p, "setup_save_hub");
    let before = inspect_mounted(&f, p);
    f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":request["request_id"],"ok":false,"warning":"Save failed"}));
    let s = inspect(&f, p);
    let error = s.settings("add_hub_error");
    assert_eq!(error["text"], "Save failed");
    assert_eq!(
        s.settings("add_hub_form")["height"].as_f64().unwrap(),
        before.settings("add_hub_form")["height"].as_f64().unwrap()
            + error["height"].as_f64().unwrap()
            + 8.0
    );
    assert_eq!(s["field_editors"][0]["id"], "settings_hub_url");
    assert_eq!(s["settings_rebuild_deferred"], true);
    assert!(s.settings("settings_hub_issuer").is_null());
    f.send(p, json!({"op":"test_end_editing"}));
    let settled = inspect(&f, p);
    assert_eq!(settled["settings_rebuild_deferred"], false);
    assert_eq!(settled.settings("add_hub_error")["text"], "Save failed");
    assert!(
        settled.settings("add_hub_form")["height"].as_f64().unwrap()
            > before.settings("add_hub_form")["height"].as_f64().unwrap()
    );
    assert!(s.settings("settings_error_banner").is_null());
    assert!(s.menu("menu_error_row").is_null());
}

fn focus(f: &Fixture, p: usize, id: &str) {
    f.send(p, json!({"op":"test_focus_field","id":id}));
    assert_eq!(inspect(f, p)["field_editors"][0]["id"], id);
}

fn assert_same_active_editor(before: &Value, after: &Value, field: &str, scroll: &str) {
    let editor = &before["field_editors"][0];
    assert_eq!(editor["id"], field);
    assert_eq!(editor["attached"], true);
    for key in [
        "instance",
        "id",
        "attached",
        "marked",
        "can_undo",
        "selection_location",
        "selection_length",
    ] {
        assert_eq!(
            after["field_editors"][0][key], editor[key],
            "{field}: {key}"
        );
    }
    assert_eq!(
        after.settings(field)["instance"],
        before.settings(field)["instance"]
    );
    assert_eq!(
        after.settings(scroll)["content_x"],
        before.settings(scroll)["content_x"],
        "{scroll}: horizontal offset"
    );
    assert_eq!(
        after.settings(field)["window_y"],
        before.settings(field)["window_y"],
        "{field}: mounted position"
    );
}

pub(super) fn install_delayed_role_denied_sign_in(f: &Fixture) -> std::path::PathBuf {
    let (_, issuer) = spawn_oidc_role_denied_provider(f, false);
    fs::write(&f.config, json!({"default_hub":"work", "hubs":{"local":{"url":"local://"},
        "work":{"url":issuer,"authMode":"oidc","issuer":issuer,"clientId":"client","redirectPort":0}}}).to_string()).unwrap();
    let browser = f.dir.join("browser");
    script(
        &browser,
        r#"#!/usr/bin/env python3
import pathlib, sys, time, urllib.parse as u, urllib.request as r
home = pathlib.Path.home()
with (home / 'browser-invocations').open('a') as log:
    log.write('opened\n')
# Keep the callback gated for the full ClosedLoop observation budget.
deadline = time.monotonic() + 24
while not (home / 'complete-sign-in').exists():
    if time.monotonic() >= deadline:
        sys.exit(1)
    time.sleep(0.01)
args = u.parse_qs(u.urlparse(sys.argv[1]).query)
r.urlopen(args['redirect_uri'][0] + '?' + u.urlencode({'state': args['state'][0], 'code': args['nonce'][0]}), timeout=5).read()
"#,
    );
    browser
}

#[test]
fn real_sign_in_stays_pending_across_menu_and_settings_until_correlated_receipt() {
    let f = Fixture::new(json!({}));
    let browser = install_delayed_role_denied_sign_in(&f);
    let mut cycle = ClosedLoop::with_env(&f, &[("CITO_BROWSER_BIN", browser.to_str().unwrap())]);
    cycle.until(|s| {
        s.menu("other_hub_attention:work")["enabled"] == true
            || s.menu("login:work")["enabled"] == true
    });
    if cycle.inspect().menu("login:work").is_null() {
        cycle.pick("menu_hub_picker", "work");
    }
    cycle.until(|s| s.menu("login:work")["text"] == "Sign In…");
    cycle.control("login:work");
    wait(|| f.home.join("browser-invocations").exists());
    cycle.control("open_settings");
    cycle.control("settings_tab:channels");
    if cycle.inspect()["settings_channel_hub"] != "work" {
        cycle.pick("channel_hub_picker", "work");
    }
    let pending = cycle.until(|s| s.settings("sign_in_inbox")["text"] == "Signing In…");
    assert_eq!(pending.menu("login:work")["enabled"], false);
    assert_eq!(pending.settings("sign_in_inbox")["enabled"], false);
    cycle.control("sign_in_inbox");
    fs::write(f.home.join("complete-sign-in"), "").unwrap();
    let denied = cycle.until(|s| {
        s["pending_controls"] == json!([])
            && s.settings("sign_in_inbox")["text"] == "Switch Account"
            && s.menu("login:work")["text"] == "Switch Account"
            && s.menu("hub_error:work")["text"] == "work · Account lacks required role"
    });
    assert_eq!(denied.menu("login:work")["enabled"], true);
    assert_eq!(
        fs::read_to_string(f.home.join("browser-invocations")).unwrap(),
        "opened\n"
    );
}

#[test]
fn rejected_sign_in_stays_with_its_hub_after_the_operator_switches_away() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    for hub in frame["hubs"].as_array_mut().unwrap() {
        hub["status"] = json!("auth_required");
        hub["auth_mode"] = json!("oidc");
        hub["can_login"] = json!(true);
    }
    send_ui_fixture(&f, p, frame);
    f.send(p, json!({"op":"test_menu_open"}));
    f.send(
        p,
        json!({"op":"test_pick","id":"menu_hub_picker","choice":"work"}),
    );
    f.send(p, json!({"op":"test_control","id":"login:work"}));
    let work = latest(&f, p, "hub_action");
    assert_eq!(work["hub"], "work");
    f.send(
        p,
        json!({"op":"test_pick","id":"menu_hub_picker","choice":"personal"}),
    );
    let failure = super::settlement::rejected_hub_action(&f, &work);
    assert_eq!(failure["operation"], "hub_action");
    assert_eq!(failure["target"]["hub"], "work");
    f.send(p, failure.clone());
    let away = inspect_mounted(&f, p);
    assert_eq!(away["pending_controls"], json!([]));
    assert!(away.menu("menu_error_row").is_null());
    f.send(
        p,
        json!({"op":"test_pick","id":"menu_hub_picker","choice":"work"}),
    );
    let back = inspect_mounted(&f, p);
    let diagnostic = format!("Sign-in failed: {}", failure["error"].as_str().unwrap());
    assert!(nodes(&back.menu("menu_recovery_error:work")["children"])
        .iter()
        .any(|node| node["text"] == diagnostic));
    assert!(back.menu("menu_error_row").is_null());
    assert_eq!(back.menu("login:work")["enabled"], true);
}

#[test]
fn inbox_sign_in_and_cached_channel_actions_follow_live_readiness_during_editing() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["can_login"] = json!(true);
    cfg["hubs"][0]["human_state_status"] = json!("current");
    cfg["channels"][0]["configured"] = json!(true);
    cfg["channels"][0]["status"] = json!("ready");
    cfg["channels"][0]["fields"][1]["value"] = json!("saved");
    open(&f, p, &cfg, "channels");
    control(&f, p, "edit_user_channel:channel");
    let field = "channel_field:channel:account";
    input(&f, p, field, "draft");
    focus(&f, p, field);
    let before = inspect(&f, p);
    assert_eq!(
        before.settings("settings_channel_status:channel")["text"],
        "Connected"
    );
    assert_eq!(before.settings("save_channel:channel")["enabled"], true);

    let mut live = state();
    live["hubs"][0]["auth_mode"] = json!("token");
    for (status, summary) in [
        ("connecting", "Connecting…"),
        ("disconnected", "Hub unavailable"),
        ("auth_required", "Access token required"),
    ] {
        live["hubs"][0]["status"] = json!(status);
        send_ui_fixture(&f, p, live.clone());
        let unavailable = inspect(&f, p);
        let status_label = unavailable.settings("inbox_control_summary");
        assert_eq!(status_label["text"], summary);
        if status == "auth_required" {
            let guidance =
                "Access token required — Check or replace the shared access token in Edit.";
            assert_eq!(status_label["tooltip"], guidance);
            assert_eq!(status_label["accessibility_label"], guidance);
        }
        assert_eq!(unavailable.settings("toggle_inbox")["enabled"], false);
        assert!(unavailable.settings("sign_in_inbox").is_null());
    }
    live["hubs"][0]["auth_mode"] = json!("oidc");
    live["hubs"][0]["can_login"] = json!(true);
    send_ui_fixture(&f, p, live.clone());
    let signed_out = inspect(&f, p);
    assert_same_active_editor(&before, &signed_out, field, "settings_channels_tab");
    assert_eq!(signed_out.settings("inbox_control_bar")["height"], 50);
    assert_eq!(
        signed_out.settings("inbox_control_summary")["text"],
        "Sign-in required"
    );
    assert_eq!(
        signed_out.settings("settings_channel_status:channel")["text"],
        "Sign-in required"
    );
    for id in [
        "toggle_inbox",
        "save_channel:channel",
        "test_channel:channel",
        "toggle_channel:channel",
        "more_channel:channel",
    ] {
        assert_eq!(signed_out.settings(id)["enabled"], false, "{id}");
    }
    assert_eq!(signed_out.settings("sign_in_inbox")["text"], "Sign In…");
    control(&f, p, "test_channel:channel");
    assert!(f.frames_for(p, "channel_test").next().is_none());
    control(&f, p, "sign_in_inbox");
    let pending = inspect(&f, p);
    assert_eq!(pending.settings("sign_in_inbox")["text"], "Signing In…");
    assert_eq!(pending.settings("sign_in_inbox")["enabled"], false);
    let login = latest(&f, p, "hub_action");
    assert_eq!(login["hub"], "personal");
    assert_eq!(login["action"], "login");

    live["hubs"][0]["status"] = json!("connected");
    live["source_op"] = json!("hub_action");
    live["request_id"] = login["request_id"].clone();
    live["ok"] = json!(true);
    send_ui_fixture(&f, p, live);
    let recovered = inspect(&f, p);
    assert!(recovered.settings("sign_in_inbox").is_null());
    assert_eq!(recovered.settings(field)["text"], "draft");
    assert_eq!(recovered.settings("save_channel:channel")["enabled"], true);
    assert_eq!(recovered.settings("test_channel:channel")["enabled"], true);
}

#[test]
fn delayed_hub_save_failure_preserves_the_active_draft_editor() {
    for marked in [false, true] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        cfg["host_hub"]["enabled"] = json!(true);
        open(&f, p, &cfg, "hubs");
        control(&f, p, "open_add_hub");
        control(&f, p, "settings_hub_auth:oidc");
        let field = "settings_hub_url";
        input(&f, p, "settings_hub_name", "studio");
        input(&f, p, field, "https://hub.example.com");
        control(&f, p, "submit_add_hub");
        let request = latest(&f, p, "setup_save_hub");
        focus(&f, p, field);
        f.send(
            p,
            json!({"op":"test_clipboard","text":"https://draft.example.com"}),
        );
        f.send(p, json!({"op":"test_settings_key","key":"command-v"}));
        if marked {
            f.send(p, json!({"op":"test_editor_marked","value":"/draft"}));
        }
        f.send(p, json!({"op":"test_settings_scroll","offset":0}));
        let before = inspect(&f, p);
        assert_eq!(before["field_editors"][0]["marked"], marked);
        assert_eq!(before["field_editors"][0]["can_undo"], true);
        assert_eq!(before["pending_hub_save"], request["request_id"]);
        assert!(before.settings("add_hub_error").is_null());

        let mut failure = json!({"op":"settings","source_op":"setup_save_hub","request_id":request["request_id"],"ok":false,"error":"Save failed"});
        if marked {
            failure["settings"] = cfg;
        }
        send_ui_fixture(&f, p, failure);
        let after = inspect(&f, p);
        let scroll = "settings_hubs_tab";
        assert_same_active_editor(&before, &after, field, scroll);
        assert_eq!(after["pending_hub_save"], "");
        assert_eq!(after.settings("submit_add_hub")["enabled"], true);
        assert!(after.settings("add_hub_error").is_null());
        assert_eq!(
            after.settings("settings_error_label")["text"],
            "Save failed"
        );
        if !marked {
            f.send(p, json!({"op":"test_settings_key","key":"command-z"}));
            assert_eq!(
                inspect(&f, p).settings(field)["text"],
                "https://hub.example.com"
            );
        }

        f.send(p, json!({"op":"test_end_editing"}));
        let ended = inspect(&f, p);
        assert_eq!(ended["settings_rebuild_deferred"], false);
        assert!(ended.settings("add_hub_error").is_null());
        assert_eq!(
            ended.settings("settings_error_label")["text"],
            "Save failed"
        );
    }
}

#[test]
fn delayed_sibling_save_failures_keep_the_active_editor() {
    for marked in [false, true] {
        for (tab, field, save, op, draft, error_id) in [
            (
                "hubs",
                "host_hub_port",
                "apply_host_hub_port",
                "set_host_hub",
                "5302",
                "host_hub_error",
            ),
            (
                "channels",
                "channel_field:channel:account",
                "save_channel:channel",
                "channel_save",
                "draft",
                "settings_error_label",
            ),
        ] {
            let (f, p) = ui_fixture();
            let mut cfg = settings();
            cfg["host_hub"]["enabled"] = json!(true);
            open(&f, p, &cfg, tab);
            if tab == "hubs" {
                control(&f, p, "host_hub_options");
            }
            input(
                &f,
                p,
                field,
                if tab == "hubs" { "5301" } else { "submitted" },
            );
            control(&f, p, save);
            let request = latest(&f, p, op);
            focus(&f, p, field);
            f.send(p, json!({"op":"test_clipboard","text":draft}));
            f.send(p, json!({"op":"test_settings_key","key":"command-v"}));
            if marked {
                f.send(p, json!({"op":"test_editor_marked","value":"3"}));
            }
            let before = inspect(&f, p);
            assert_eq!(before["field_editors"][0]["marked"], marked);
            assert_eq!(before["field_editors"][0]["can_undo"], true);
            assert!(!before["pending_controls"].as_array().unwrap().is_empty());
            let mut failure = json!({"op":"settings","source_op":op,"request_id":request["request_id"],"ok":false,"error":"Save failed"});
            if tab == "hubs" && marked {
                cfg["host_hub"]["error"] = json!("Save failed");
                failure["settings"] = cfg;
            }
            send_ui_fixture(&f, p, failure);
            let after = inspect(&f, p);
            assert_same_active_editor(&before, &after, field, &format!("settings_{tab}_tab"));
            assert_eq!(after["pending_controls"], json!([]));
            assert_eq!(after.settings(save)["enabled"], true);
            assert_eq!(after.settings(error_id)["text"], "Save failed");
        }
    }
}

#[test]
fn successful_hub_save_collapses_the_form_and_transfers_editor_focus() {
    for pointer in [false, true] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        open(&f, p, &cfg, "hubs");
        control(&f, p, "open_add_hub");
        input(&f, p, "settings_hub_name", "Work Internal");
        input(&f, p, "settings_hub_url", "https://hub.example.com");
        focus(&f, p, "settings_hub_url");
        let before = inspect(&f, p);
        let submit = if pointer {
            json!({"op":"test_control","id":"submit_add_hub","pointer":true})
        } else {
            json!({"op":"test_settings_key","key":"return","via":"field"})
        };
        send_ui_fixture(&f, p, submit);
        let save = latest(&f, p, "setup_save_hub");
        assert_eq!(save["name"], "Work-Internal");
        assert_same_active_editor(
            &before,
            &inspect(&f, p),
            "settings_hub_url",
            "settings_hubs_tab",
        );
        cfg["hubs"].as_array_mut().unwrap().push(json!({"name":"Work-Internal","url":"https://hub.example.com","enabled":true,"is_default":false,"status":"connected","auth_mode":"none"}));
        f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":save["request_id"],"ok":true,"settings":cfg}));
        let settled = inspect(&f, p);
        assert!(settled.settings("add_hub_form").is_null());
        assert_eq!(settled["field_editors"], json!([]));
        assert_eq!(settled["settings_rebuild_deferred"], false);
        assert_eq!(
            settled.settings("hub_options:Work-Internal")["focused"],
            true
        );
    }
}

#[test]
fn delayed_save_failures_keep_the_refocused_unchanged_editor() {
    for (tab, field, save, op, value, error_id, full) in [
        (
            "hubs",
            "settings_hub_url",
            "submit_add_hub",
            "setup_save_hub",
            "https://hub.example.com",
            "add_hub_error",
            false,
        ),
        (
            "hubs",
            "settings_hub_url",
            "submit_add_hub",
            "setup_save_hub",
            "https://hub.example.com",
            "add_hub_error",
            true,
        ),
        (
            "channels",
            "channel_field:channel:account",
            "save_channel:channel",
            "channel_save",
            "alice",
            "settings_error_label",
            true,
        ),
    ] {
        let (f, p) = ui_fixture();
        let mut cfg = settings();
        cfg["host_hub"]["enabled"] = json!(true);
        if tab == "channels" {
            let mut second = cfg["channels"][0].clone();
            second["id"] = json!("second");
            cfg["channels"].as_array_mut().unwrap().push(second);
        }
        open(&f, p, &cfg, tab);
        if tab == "hubs" {
            control(&f, p, "open_add_hub");
            control(&f, p, "settings_hub_auth:oidc");
            input(&f, p, "settings_hub_name", "studio");
        }
        input(&f, p, field, value);
        focus(&f, p, field);
        let focused = inspect(&f, p);
        if tab == "hubs" && !full {
            f.send(p, json!({"op":"test_control","id":save,"pointer":true}));
        } else if tab == "hubs" {
            f.send(
                p,
                json!({"op":"test_settings_key","key":"return","via":"field"}),
            );
        } else {
            control(&f, p, save);
        }
        let request = latest(&f, p, op);
        if tab == "hubs" {
            assert_same_active_editor(&focused, &inspect(&f, p), field, "settings_hubs_tab");
        } else {
            f.send(p, json!({"op":"test_end_editing"}));
            assert_eq!(inspect(&f, p)["field_editors"], json!([]));
            focus(&f, p, field);
        }
        let offset = if tab == "hubs" { 12 } else { 10_000 };
        f.send(p, json!({"op":"test_settings_scroll","offset":offset}));
        let before = inspect(&f, p);
        let scroll = format!("settings_{tab}_tab");
        assert!(before.settings(&scroll)["content_y"].as_f64().unwrap() > 0.0);
        assert_eq!(before["field_editors"][0]["marked"], false);
        assert_eq!(before.settings(field)["text"], value);
        assert_eq!(before.settings(save)["enabled"], false);
        assert!(before.settings(error_id).is_null());

        let mut failure = json!({"op":"settings","source_op":op,"request_id":request["request_id"],"ok":false,"error":"Save failed"});
        if full {
            failure["settings"] = cfg;
        }
        if tab == "channels" {
            failure["hub"] = request["hub"].clone();
            failure["channel_id"] = request["channel_id"].clone();
        }
        send_ui_fixture(&f, p, failure);
        let after = inspect(&f, p);
        assert_same_active_editor(&before, &after, field, &scroll);
        assert_eq!(after.settings(field)["text"], value);
        assert_eq!(after["pending_hub_save"], "");
        assert_eq!(after["pending_controls"], json!([]));
        assert_eq!(
            after.settings(save)["instance"],
            before.settings(save)["instance"]
        );
        assert_eq!(after.settings(save)["enabled"], true);
        let error = after.settings(error_id);
        assert_eq!(error["text"], "Save failed");
        assert_eq!(error["hidden"], false);
        if tab == "hubs" {
            let error_y = after.settings("add_hub_form")["y"].as_f64().unwrap()
                + error["y"].as_f64().unwrap();
            let viewport = after.settings(&scroll);
            let bottom = viewport["content_y"].as_f64().unwrap();
            assert!(error_y >= bottom);
            assert!(
                error_y + error["height"].as_f64().unwrap()
                    <= bottom + viewport["height"].as_f64().unwrap()
            );
        }
    }
}

#[test]
fn real_host_and_invite_receipts_settle_the_initiating_request() {
    let f = Fixture::new(json!({"host_hub":{"bind":"127.0.0.1","port":port()}}));
    f.recording_daemon();
    let p = start(&f);
    send_ui_fixture(&f, p, f.snapshot());
    control(&f, p, "open_settings");
    control(&f, p, "settings_tab:hubs");
    inspect(&f, p);
    for operation in ["set_host_hub", "paste_hub_invite"] {
        if operation == "set_host_hub" {
            control(&f, p, "toggle_host_hub");
        } else {
            f.send(
                p,
                json!({"op":"test_clipboard","text":"http://127.0.0.1:1"}),
            );
            control(&f, p, "paste_hub_invite");
        }
        let request = latest(&f, p, operation);
        let (status, response) = f.action(request.clone());
        assert_eq!(status, 200, "{response}");
        let frame_op = if operation == "paste_hub_invite" {
            assert_eq!(request["parse_only"], true);
            "hub_invite"
        } else {
            assert_eq!(response["committed"], true);
            "settings"
        };
        let mut receipt = Value::Null;
        wait(|| {
            receipt = fs::read_to_string(f.home.join("ui-frames"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find(|frame| {
                    frame["op"] == frame_op && frame["request_id"] == request["request_id"]
                })
                .unwrap_or(Value::Null);
            !receipt.is_null()
        });
        assert_eq!(receipt["source_op"], operation);
        f.send(p, receipt);
        if operation == "set_host_hub" {
            let previous = f.output(p, true).matches("state hubs=").count();
            let mut live = None;
            wait(|| {
                live = ui_frames(&f).into_iter().find(|frame| {
                    frame["op"] == "state"
                        && frame["request_id"] == request["request_id"]
                        && frame["hubs"].is_array()
                        && frame["listeners"].is_array()
                });
                live.is_some()
            });
            f.send(p, live.unwrap());
            inspect_mounted(&f, p);
            assert_eq!(
                f.output(p, true).matches("state hubs=").count(),
                previous + 1
            );
        }
        let settled = inspect_mounted(&f, p);
        assert_eq!(settled["pending_controls"], json!([]));
        if operation == "paste_hub_invite" {
            assert_eq!(
                settled.settings("settings_hub_url")["text"],
                "http://127.0.0.1:1"
            );
            assert_eq!(f.frames_for(p, "setup_save_hub").count(), 0);
        }
    }
}

#[test]
fn url_only_oidc_edit_discovers_destination_metadata_and_preserves_overrides() {
    use std::net::TcpListener;
    let f = Fixture::new(
        json!({"hubs":{"personal":{"url":"https://old.example.com","authMode":"oidc","issuer":"https://old-id.example.com","clientId":"old-client","redirectPort":8400}}}),
    );
    let p = start(&f);
    let mut cfg = settings();
    cfg["hubs"][0] = json!({"name":"personal","url":"https://old.example.com","auth_mode":"oidc","enabled":true,"is_default":true,"status":"connected","issuer":"https://old-id.example.com","client_id":"old-client","redirect_port":8400,"is_builtin":false});
    open(&f, p, &cfg, "hubs");
    control(&f, p, "hub_options:personal");
    control(&f, p, "edit_hub:personal");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut stream = loop {
            assert!(
                std::time::Instant::now() < deadline,
                "No Hub health request"
            );
            match listener.accept() {
                Ok((stream, _)) => match read_mock_request(&stream) {
                    Ok(request) => {
                        assert_eq!(request.line, "GET /health HTTP/1.1");
                        break stream;
                    }
                    // An empty preflight connection is not the discovery request.
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => continue,
                    Err(error) => panic!("Hub health request: {error}"),
                },
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!("Hub health listener: {error}"),
            }
        };
        stream
            .set_write_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let body = json!({"ok":true,"auth_mode":"oidc","oidc":{"issuer":"https://new-id.example.com","client_id":"new-client","redirect_port":8500}}).to_string();
        reply_mock_http(&mut stream, "200 OK", "application/json", body.as_bytes()).unwrap();
    });
    drop(std::net::TcpStream::connect(url.strip_prefix("http://").unwrap()).unwrap());
    input(&f, p, "settings_hub_url", &url);
    input(&f, p, "settings_hub_redirect_port", " 8400 ");
    control(&f, p, "submit_add_hub");
    let request = latest(&f, p, "setup_save_hub");
    assert_eq!(request["expected_url"], "https://old.example.com");
    for key in ["issuer", "client_id", "redirect_port"] {
        assert!(request.get(key).is_none(), "{request}");
    }
    f.daemon(&[]);
    let (status, response) = f.action(request.clone());
    assert_eq!(status, 200, "{response}");
    server.join().unwrap();
    let saved: Value = read_json(&f.config);
    let adopted = &saved["hubs"]["personal"];
    assert_eq!(adopted["issuer"], "https://new-id.example.com");
    assert_eq!(adopted["clientId"], "new-client");
    assert_eq!(adopted["redirectPort"], 8500);
    f.send(p, json!({"op":"error","source_op":"setup_save_hub","request_id":request["request_id"],"error":"Retry"}));
    input(&f, p, "settings_hub_issuer", "https://override.example.com");
    input(&f, p, "settings_hub_client_id", "");
    input(&f, p, "settings_hub_redirect_port", " 0 ");
    control(&f, p, "submit_add_hub");
    let explicit = latest(&f, p, "setup_save_hub");
    assert_eq!(explicit["issuer"], "https://override.example.com");
    assert_eq!(explicit.get("client_id"), Some(&Value::Null));
    assert_eq!(explicit["redirect_port"], 0);
}

#[test]
fn v49_oidc_two_rows_discovery_edit_clear_and_invite_aliases() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0]["is_builtin"] = json!(false);
    cfg["hubs"][0]["auth_mode"] = json!("oidc");
    cfg["hubs"][0]["url"] = json!("https://hub.example.com");
    cfg["hubs"][0]["redirect_port"] = json!(4317);
    cfg["hubs"][0]["issuer"] = json!("https://id.example.com");
    cfg["hubs"][0]["client_id"] = json!("desktop");
    open(&f, p, &cfg, "hubs");
    control(&f, p, "hub_options:personal");
    control(&f, p, "edit_hub:personal");
    let collapsed = inspect(&f, p);
    let management_height = collapsed.settings("hub_management_section")["height"]
        .as_u64()
        .unwrap();
    assert_eq!(
        collapsed.settings("add_hub_form")["height"],
        COLLAPSED_OIDC_FORM_HEIGHT + management_height
    );
    let summary = collapsed.settings("hub_oidc_discovery_summary");
    assert_eq!(summary["text"], "OIDC: id.example.com · Auto-discovered");
    assert_eq!(
        summary["tooltip"],
        "Issuer: https://id.example.com\nClient ID: desktop\nRedirect port: 4317"
    );
    assert!(collapsed.settings("settings_hub_issuer").is_null());
    control(&f, p, "manual_hub_oidc");
    let s = inspect(&f, p);
    assert_eq!(
        s.settings("add_hub_form")["height"],
        EXPANDED_OIDC_FORM_HEIGHT + management_height
    );
    assert_eq!(s.settings("settings_hub_redirect_port")["text"], "4317");
    let client = s.settings("settings_hub_client_id");
    let port = s.settings("settings_hub_redirect_port");
    assert!(client["width"].as_f64().unwrap() >= 165.0);
    assert!(port["width"].as_f64().unwrap() >= 165.0);
    assert_eq!(client["y"], port["y"]);
    assert_eq!(client["placeholder"], "Auto-discovered");
    assert!(
        s.settings("settings_hub_issuer")["y"].as_f64().unwrap() > client["y"].as_f64().unwrap()
    );
    input(&f, p, "settings_hub_redirect_port", "4318");
    assert_eq!(inspect(&f, p).settings("manual_hub_oidc")["enabled"], false);
    control(&f, p, "manual_hub_oidc");
    assert_eq!(
        inspect(&f, p).settings("settings_hub_redirect_port")["text"],
        "4318"
    );
    input(&f, p, "settings_hub_redirect_port", "4317");
    assert_eq!(inspect(&f, p).settings("manual_hub_oidc")["enabled"], true);
    control(&f, p, "manual_hub_oidc");
    assert_eq!(
        inspect(&f, p).settings("add_hub_form")["height"],
        COLLAPSED_OIDC_FORM_HEIGHT + management_height
    );
    control(&f, p, "submit_add_hub");
    let saved = latest(&f, p, "setup_save_hub");
    // Reverting the draft is not an override. Only a deliberate clear sends null.
    for key in ["issuer", "client_id", "redirect_port"] {
        assert!(saved.get(key).is_none(), "{key}");
    }
    assert_eq!(inspect(&f, p).settings("submit_add_hub")["text"], "Saving…");
    f.send(p,json!({"op":"settings","source_op":"setup_save_hub","request_id":saved["request_id"],"ok":false,"settings":cfg,"error":"Try again"}));
    let failed = inspect(&f, p);
    assert_eq!(failed.settings("add_hub_error")["text"], "Try again");
    assert!(failed.settings("settings_hub_redirect_port").is_null());
    assert_eq!(failed["settings_rebuild_deferred"], true);
    f.send(p, json!({"op":"test_end_editing"}));
    let expanded = inspect_mounted(&f, p);
    assert_eq!(expanded["settings_rebuild_deferred"], false);
    assert_eq!(
        expanded.settings("settings_hub_redirect_port")["text"],
        "4317"
    );
    assert_eq!(
        expanded.settings("settings_hub_client_id")["text"],
        "desktop"
    );
    for id in [
        "settings_hub_issuer",
        "settings_hub_client_id",
        "settings_hub_redirect_port",
    ] {
        input(&f, p, id, "");
    }
    control(&f, p, "submit_add_hub");
    let cleared = latest(&f, p, "setup_save_hub");
    let empty = inspect(&f, p);
    let client = empty.settings("settings_hub_client_id");
    assert_eq!(client["text"], "");
    assert!(
        client["label_measured_width"].as_f64().unwrap() <= client["label_width"].as_f64().unwrap()
    );
    for key in ["issuer", "client_id", "redirect_port"] {
        assert_eq!(cleared.get(key), Some(&Value::Null));
    }
    focus(&f, p, "settings_hub_url");
    f.send(p, json!({"op":"test_settings_key","key":"escape"}));
    let pending = inspect(&f, p);
    assert_eq!(pending["pending_hub_save"], cleared["request_id"]);
    assert!(pending.settings("confirmation_sheet").is_null());
    f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":cleared["request_id"],"ok":true,"committed":true}));
    let settled = inspect(&f, p);
    assert_eq!(settled["pending_hub_save"], "");
    assert!(settled.settings("add_hub_form").is_null());
    control(&f, p, "open_add_hub");
    control(&f, p, "settings_hub_auth:oidc");
    input(&f, p, "settings_hub_name", "studio");
    input(&f, p, "settings_hub_url", "https://hub.example.com");
    control(&f, p, "submit_add_hub");
    let discovered = latest(&f, p, "setup_save_hub");
    assert_eq!(
        inspect(&f, p).settings("add_hub_form")["height"],
        COLLAPSED_OIDC_FORM_HEIGHT
    );
    assert!(discovered.get("issuer").is_none());
    assert!(discovered.get("client_id").is_none());
    assert!(discovered.get("redirect_port").is_none());
    control(&f, p, "cancel_add_hub");
    control(&f, p, "open_add_hub");
    for (alias, port_value) in ["redirect_port", "redirectPort", "oidcRedirectPort"]
        .into_iter()
        .flat_map(|alias| [(alias, json!(4319)), (alias, json!("4319"))])
    {
        input(
            &f,
            p,
            "settings_hub_url",
            "cito setup --url https://hub.example.com",
        );
        let request = latest(&f, p, "paste_hub_invite");
        let mut config =
            json!({"url":"https://hub.example.com","auth_mode":"oidc","clientId":"desktop"});
        config[alias] = port_value;
        f.send(
            p,
            json!({"op":"hub_invite","request_id":request["request_id"],"config":config}),
        );
        let s = inspect(&f, p);
        assert_eq!(s.settings("settings_hub_redirect_port")["text"], "4319");
        assert_eq!(s.settings("settings_hub_client_id")["text"], "desktop");
        assert_eq!(
            s.settings("add_hub_form")["height"],
            EXPANDED_OIDC_FORM_HEIGHT
        );
    }
    // Drafts keep their fields visible even when the manual disclosure flag is off.
    input(&f, p, "settings_hub_redirect_port", "65536");
    control(&f, p, "manual_hub_oidc");
    let invalid = inspect(&f, p);
    assert_eq!(
        invalid.settings("settings_hub_redirect_port")["text"],
        "65536"
    );
    let error = invalid.settings("add_hub_error");
    assert_eq!(
        invalid.settings("add_hub_form")["height"].as_f64().unwrap(),
        EXPANDED_OIDC_FORM_HEIGHT as f64 + error["height"].as_f64().unwrap() + 8.0
    );
    control(&f, p, "submit_add_hub");
    assert_eq!(
        inspect(&f, p).settings("add_hub_error")["text"],
        "Redirect port must be an integer from 0 to 65535."
    );
    assert_eq!(latest(&f, p, "setup_save_hub"), discovered);
}

#[test]
fn v49_passive_editor_refresh_preserves_undo_and_ime_until_end_editing() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    open(&f, p, &cfg, "hubs");
    control(&f, p, "open_add_hub");
    focus(&f, p, "settings_hub_name");
    f.send(p, json!({"op":"test_clipboard","text":"draft"}));
    f.send(p, json!({"op":"test_settings_key","key":"command-v"}));
    let before = inspect(&f, p);
    assert_eq!(before["field_editors"][0]["can_undo"], true);
    cfg["launch_at_login"] = json!(true);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let passive = inspect(&f, p);
    assert_eq!(passive["settings_rebuild_deferred"], false);
    assert_eq!(
        passive.settings("settings_launch_at_login")["accessibility_value"],
        1
    );
    assert_eq!(passive["field_editors"], before["field_editors"]);
    f.send(p, json!({"op":"test_settings_key","key":"command-z"}));
    assert_eq!(inspect(&f, p).settings("settings_hub_name")["text"], "");
    f.send(p, json!({"op":"test_editor_marked","value":"composition"}));
    cfg["launch_at_login"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    let composing = inspect(&f, p);
    assert_eq!(composing["field_editors"][0]["marked"], true);
    f.send(p, json!({"op":"test_key_event","surface":"settings","character":"2","key_code":19,"modifiers":["command"]}));
    let blocked = inspect(&f, p);
    assert_eq!(blocked["settings_tab"], "hubs");
    // The event loop may close an automatic undo group without touching the preedit.
    for key in [
        "id",
        "instance",
        "attached",
        "marked",
        "can_undo",
        "selection_length",
        "selection_location",
    ] {
        assert_eq!(
            blocked["field_editors"][0][key], composing["field_editors"][0][key],
            "{key}"
        );
    }
    assert_eq!(composing["settings_rebuild_deferred"], false);
    assert_eq!(
        composing.settings("settings_launch_at_login")["accessibility_value"],
        0
    );
    f.send(p, json!({"op":"test_end_editing"}));
    let ended = inspect(&f, p);
    assert_eq!(ended["settings_rebuild_deferred"], false);
    assert_eq!(ended["settings_launch_at_login"], false);
}

#[test]
fn state_replaces_nested_attachments_and_updates_scalars() {
    let (f, p) = ui_fixture();
    let mut frame = state();
    frame["hubs"][0]["attachments"] = json!((0..129).map(|i| json!({"channel_id":format!("device-{i}"),"location":"device","display_name":format!("Device {i}"),"availability":"ACTIVE","is_local":false})).collect::<Vec<_>>());
    send_ui_fixture(&f, p, frame.clone());
    assert_eq!(inspect(&f, p)["hub_attachment_counts"]["personal"], 129);
    frame["unread_count"] = json!(9);
    frame["hubs"][0]["status"] = json!("disconnected");
    frame["hubs"][0]["attachments"]
        .as_array_mut()
        .unwrap()
        .pop();
    send_ui_fixture(&f, p, frame);
    let s = inspect(&f, p);
    assert_eq!(s["hub_attachment_counts"]["personal"], 128);
    assert_eq!(s["unread_count"], 9);
    assert!(s["items"].to_string().contains("Offline"));
}

#[test]
fn oidc_edit_keeps_newer_overrides_when_discovery_arrives_after_the_receipt() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["hubs"][0] = json!({"name":"personal","url":"https://old.example.com","auth_mode":"oidc","enabled":true,"is_default":true,"status":"connected","issuer":"https://old-id.example.com","client_id":"old-client","redirect_port":8400});
    open(&f, p, &cfg, "hubs");
    control(&f, p, "hub_options:personal");
    control(&f, p, "edit_hub:personal");
    input(&f, p, "settings_hub_url", "https://new.example.com");
    control(&f, p, "submit_add_hub");
    let first = latest(&f, p, "setup_save_hub");
    input(&f, p, "settings_hub_issuer", "https://override.example.com");
    f.send(p, json!({"op":"settings","source_op":"setup_save_hub","request_id":first["request_id"],"ok":true,"committed":true}));
    cfg["hubs"][0]["url"] = first["url"].clone();
    cfg["hubs"][0]["issuer"] = json!("https://new-id.example.com");
    cfg["hubs"][0]["client_id"] = json!("new-client");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let form = inspect(&f, p);
    assert_eq!(
        form.settings("settings_hub_client_id")["text"],
        "new-client"
    );
    input(&f, p, "settings_hub_url", "https://old.example.com");
    control(&f, p, "submit_add_hub");
    let second = latest(&f, p, "setup_save_hub");
    assert_eq!(second["original_name"], "personal");
    assert_eq!(second["issuer"], "https://override.example.com");
    assert!(second.get("client_id").is_none());
    assert!(second.get("redirect_port").is_none());
}

#[test]
fn delayed_inventory_error_settles_origin_without_leaking_into_selected_hub() {
    let (f, p) = ui_fixture();
    let mut cfg = settings();
    cfg["settings_hub"] = json!("personal");
    open(&f, p, &cfg, "channels");
    input(&f, p, "channel_field:channel:account", "personal-account");
    control(&f, p, "save_channel:channel");
    let request = latest(&f, p, "channel_save");
    pick(&f, p, "channel_hub_picker", "work");
    let subscription = latest(&f, p, "open_settings");
    let before = f.frames_for(p, "open_settings").count();
    cfg["settings_hub"] = json!("work");
    cfg["channel_inventory_error"] = json!("Work inventory unavailable");
    f.send(
        p,
        json!({"op":"error","source_op":"open_settings","request_id":subscription["request_id"],
        "hub":"work","error":"Work inventory unavailable"}),
    );
    // Neither the failed operation's following state nor unrelated activity may replay it.
    let mut passive = state();
    passive["unread_count"] = json!(1);
    send_ui_fixture(&f, p, passive);
    assert_eq!(
        inspect_mounted(&f, p).settings("channel_inventory_error")["text"],
        "Work inventory unavailable"
    );
    assert_eq!(f.frames_for(p, "open_settings").count(), before);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert_eq!(
        inspect(&f, p).settings("channel_inventory_error")["text"],
        "Work inventory unavailable"
    );
    cfg["settings_hub"] = json!("personal");
    cfg["channel_inventory_error"] = json!("Personal inventory unavailable");
    f.send(p,json!({"op":"settings","ok":true,"source_op":"channel_save","request_id":request["request_id"],"hub":"personal","channel_id":"channel","settings":cfg}));
    let s = inspect(&f, p);
    assert_eq!(s["pending_controls"], json!([]));
    assert_eq!(
        s.settings("channel_inventory_error")["text"],
        "Work inventory unavailable"
    );
    pick(&f, p, "channel_hub_picker", "personal");
    assert_eq!(
        inspect(&f, p).settings("channel_inventory_error")["text"],
        "Personal inventory unavailable"
    );
    pick(&f, p, "channel_hub_picker", "work");
    cfg["settings_hub"] = json!("work");
    cfg["channel_inventory_error"] = Value::Null;
    cfg["channels"][0]["can_configure_hub"] = json!(false);
    cfg["channels"][0]["hub_ready"] = json!(false);
    f.send(p, json!({"op":"settings","settings":cfg}));
    assert!(!inspect(&f, p).settings("channels_managed_notice").is_null());
    cfg["settings_hub"] = json!("personal");
    cfg["channel_inventory_error"] = json!("Personal inventory unavailable");
    f.send(p, json!({"op":"settings","settings":cfg}));
    let selected = inspect(&f, p);
    assert!(selected.settings("channel_inventory_error").is_null());
    assert!(!selected.settings("channels_managed_notice").is_null());
}
