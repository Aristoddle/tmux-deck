use crate::tmux::{
    find_in_path, is_active_agent_state, is_executable, is_generic_fleet_name, is_login_shell,
    is_semver, is_session_id, non_empty_env, resolve_fzf, resolve_reaper, sanitize_label,
    TmuxClient,
};
use std::env;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const CLAIM_LEASE_SECS: u64 = 10;
static KEY_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn mint_key() -> String {
    let ts = now_secs();
    let pid = std::process::id() as u64;
    let seq = KEY_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let rand24 = (pid ^ nanos ^ (seq.wrapping_mul(0x9e37))) & 0x00ff_ffff;
    format!("{ts:x}-{rand24:06x}")
}

fn login_shell() -> String {
    if let Some(sh) = non_empty_env("SHELL") {
        if is_executable(Path::new(&sh)) {
            return sh;
        }
    }
    "/bin/sh".to_string()
}

/// Positively verify `pid_str` has zero child processes; fail CLOSED when inspection is unavailable.
pub fn pane_has_no_children(pid_str: &str) -> bool {
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(pgrep) = find_in_path("pgrep") {
        if let Ok(out) = Command::new(pgrep).args(["-P", pid_str]).output() {
            // pgrep exits 1 when zero children exist; 0 means a child exists, >=2 means error.
            return out.status.code() == Some(1);
        }
        return false;
    }
    if let Some(ps) = find_in_path("ps") {
        if let Ok(out) = Command::new(ps).args(["-eo", "ppid="]).output() {
            if !out.status.success() {
                return false;
            }
            let text = String::from_utf8_lossy(&out.stdout);
            return text.lines().all(|ln| ln.trim() != pid_str);
        }
        return false;
    }
    false
}

pub fn find_adoptable_idle_session(tm: &TmuxClient) -> Option<(String, String)> {
    let fmt = [
        "#{session_id}",
        "#{session_name}",
        "#{@fleet_managed}",
        "#{@fleet_label}",
        "#{@fleet_pristine}",
        "#{@shell_idle}",
        "#{session_attached}",
        "#{session_windows}",
        "#{window_panes}",
        "#{@agent_state}",
        "#{pane_pid}",
        "#{pane_current_command}",
        "#{@fleet_claiming}",
    ]
    .join("\t");

    let out = tm.run(&["list-sessions", "-F", &fmt]).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|ln| ln.split('\t').collect::<Vec<_>>())
        .filter(|parts| parts.len() == 13)
        .collect();

    let now = now_secs();

    // Pass 1: strictly pristine sessions (@fleet_pristine==1 + @shell_idle==1 + unlabeled).
    // Stamp @fleet_claiming on claim so a parallel tab cannot fall through to Pass 2 and steal it.
    let strict_cond = "#{&&:#{==:#{@fleet_pristine},1},\
        #{&&:#{==:#{@fleet_label},},\
        #{&&:#{==:#{@shell_idle},1},\
        #{&&:#{m/r:^(zsh|bash|fish|sh|-zsh|-bash)$,#{pane_current_command}},\
        #{&&:#{==:#{session_attached},0},\
        #{&&:#{==:#{session_windows},1},#{==:#{window_panes},1}}}}}}}";

    for r in &rows {
        let (sid, name, label, pristine, idle, att, wins, panes, cmd) =
            (r[0], r[1], r[3], r[4], r[5], r[6], r[7], r[8], r[11]);
        if !(is_session_id(sid)
            && label.is_empty()
            && pristine == "1"
            && idle == "1"
            && att == "0"
            && wins == "1"
            && panes == "1"
            && is_login_shell(cmd))
        {
            continue;
        }
        let claim_cmd = format!(
            "set-option -q -t {sid} @fleet_claiming {now} ; set-option -qu -t {sid} @fleet_pristine ; set-option -qu -t {sid} @fleet_virgin ; display-message -p CLAIMED"
        );
        if let Ok(c) = tm.run(&[
            "if-shell",
            "-F",
            "-t",
            sid,
            strict_cond,
            &claim_cmd,
            "display-message -p SKIPPED",
        ]) {
            if c.status.success() && String::from_utf8_lossy(&c.stdout).trim() == "CLAIMED" {
                return Some((sid.to_string(), name.to_string()));
            }
        }
    }

    if env::var("TERMINAL_ADOPT_STRICT_PRISTINE").as_deref() == Ok("1") {
        return None;
    }

    // Pass 2: safe reuse of detached, idle, unlabeled generic fleet-<hex>-<hex> shell sessions.
    let idle_cond = "#{&&:#{==:#{@fleet_managed},1},\
        #{&&:#{==:#{@shell_idle},1},\
        #{&&:#{m/r:^(zsh|bash|fish|sh|-zsh|-bash)$,#{pane_current_command}},\
        #{&&:#{==:#{session_attached},0},\
        #{&&:#{==:#{session_windows},1},\
        #{&&:#{==:#{window_panes},1},\
        #{?#{m/r:^(working|blocked|error)$,#{@agent_state}},0,1}}}}}}}";

    for r in &rows {
        let (sid, name, managed, label, idle, att, wins, panes, astate, ppid, cmd, claiming) = (
            r[0], r[1], r[2], r[3], r[5], r[6], r[7], r[8], r[9], r[10], r[11], r[12],
        );
        if !(is_session_id(sid)
            && managed == "1"
            && label.is_empty()
            && is_generic_fleet_name(name)
            && idle == "1"
            && att == "0"
            && wins == "1"
            && panes == "1"
            && is_login_shell(cmd)
            && !is_active_agent_state(astate))
        {
            continue;
        }
        if let Ok(ts) = claiming.parse::<u64>() {
            if now.saturating_sub(ts) <= CLAIM_LEASE_SECS {
                continue;
            }
        }
        if !pane_has_no_children(ppid) {
            continue;
        }
        let lease_cond = format!(
            "#{{&&:{idle_cond},#{{||:#{{==:#{{@fleet_claiming}},}},#{{e|>:#{{e|-:{now},#{{@fleet_claiming}}}},{CLAIM_LEASE_SECS}}}}}}}"
        );
        let claim_cmd = format!(
            "set-option -q -t {sid} @fleet_claiming {now} ; set-option -qu -t {sid} @fleet_pristine ; set-option -qu -t {sid} @fleet_virgin ; display-message -p CLAIMED"
        );
        if let Ok(c) = tm.run(&[
            "if-shell",
            "-F",
            "-t",
            sid,
            &lease_cond,
            &claim_cmd,
            "display-message -p SKIPPED",
        ]) {
            if c.status.success() && String::from_utf8_lossy(&c.stdout).trim() == "CLAIMED" {
                return Some((sid.to_string(), name.to_string()));
            }
        }
    }
    None
}

pub fn create_managed_session(
    tm: &TmuxClient,
    start_dir: &str,
) -> Result<(String, String), String> {
    let key = mint_key();
    let name = format!("fleet-{key}");
    let mut args = vec![
        "new-session".to_string(),
        "-d".to_string(),
        "-s".to_string(),
        name.clone(),
        "-P".to_string(),
        "-F".to_string(),
        "#{session_id}".to_string(),
    ];
    if !start_dir.is_empty() && Path::new(start_dir).is_dir() {
        args.push("-c".to_string());
        args.push(start_dir.to_string());
    }
    args.push(format!("{} -l", login_shell()));
    let out = tm.run_owned(&args)?;
    if !out.status.success() {
        return Err(format!(
            "failed to create session: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let sid = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_session_id(&sid) {
        return Err(format!("unexpected session id: {sid:?}"));
    }
    let _ = tm.chain(&[
        svec(&["set-option", "-q", "-t", &sid, "@fleet_managed", "1"]),
        svec(&["set-option", "-q", "-t", &sid, "@fleet_session_key", &key]),
        svec(&["set-option", "-q", "-t", &sid, "@fleet_origin", "tmux-deck"]),
        svec(&["set-option", "-q", "-t", &sid, "@fleet_virgin", "1"]),
        svec(&["set-option", "-q", "-t", &sid, "detach-on-destroy", "on"]),
    ]);
    Ok((sid, name))
}

pub fn cmd_adopt_or_create(
    tm: &TmuxClient,
    pane: &str,
    client: &str,
    cwd: &str,
    no_adopt: bool,
    print_only: bool,
) -> i32 {
    let (pane, client_tty) = tm.resolve_pane_and_client(pane, client);
    let adopted = if no_adopt {
        None
    } else {
        find_adoptable_idle_session(tm)
    };
    let (sid, name, action) = match adopted {
        Some((s, n)) => {
            let msg = format!("reused idle shell: {n}");
            (s, n, msg)
        }
        None => {
            let mut dir = cwd.to_string();
            if dir.is_empty() && !pane.is_empty() {
                if let Ok(r) =
                    tm.run(&["display-message", "-p", "-t", &pane, "#{pane_current_path}"])
                {
                    if r.status.success() {
                        dir = String::from_utf8_lossy(&r.stdout).trim().to_string();
                    }
                }
            }
            match create_managed_session(tm, &dir) {
                Ok((s, n)) => {
                    let msg = format!("new tab: {n}");
                    (s, n, msg)
                }
                Err(e) => {
                    eprintln!("tmux-deck: {e}");
                    return 1;
                }
            }
        }
    };

    if print_only {
        println!("{sid}\t{name}");
        return 0;
    }

    let sw = if client_tty.is_empty() {
        svec(&["switch-client", "-t", &sid])
    } else {
        svec(&["switch-client", "-c", &client_tty, "-t", &sid])
    };
    let safe = action.replace('#', "##");
    let msg = if client_tty.is_empty() {
        svec(&["display-message", "--", &safe])
    } else {
        svec(&["display-message", "-c", &client_tty, "--", &safe])
    };
    let _ = tm.chain(&[
        sw,
        svec(&["set-option", "-qu", "-t", &sid, "@fleet_claiming"]),
        msg,
    ]);
    0
}

fn watch_command(tm: &TmuxClient, target_sid: &str) -> Result<Vec<String>, String> {
    let self_exe = env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let mut cmd = vec![
        "env".to_string(),
        "-u".to_string(),
        "TMUX".to_string(),
        "-u".to_string(),
        "TMUX_PANE".to_string(),
    ];
    for var in [
        "TMUX_BIN",
        "TMUX_DECK_SOCKET",
        "TMUX_FLEET_SOCKET",
        "TMUX_TMPDIR",
    ] {
        if let Some(v) = non_empty_env(var) {
            cmd.push(format!("{var}={v}"));
        }
    }
    if let Some(sp) = tm.effective_socket_path() {
        cmd.push(format!("TMUX_DECK_SOCKET_PATH={sp}"));
    }
    cmd.push(self_exe.to_string_lossy().into_owned());
    cmd.push("_watch".to_string());
    cmd.push(target_sid.to_string());
    Ok(cmd)
}

/// Create a status-off grouped mirror session, arm `destroy-unattached on` on attach,
/// and exec directly into `tmux attach-session -r -f read-only,ignore-size` (zero resident wrapper).
pub fn cmd_watch(tm: &TmuxClient, target_sid: &str) -> i32 {
    if !is_session_id(target_sid) {
        eprintln!("tmux-deck _watch: invalid session id: {target_sid:?}");
        return 2;
    }
    let mirror_name = format!("_mirror-{}", mint_key());
    let res = match tm.chain(&[
        svec(&["has-session", "-t", target_sid]),
        svec(&[
            "new-session",
            "-d",
            "-t",
            target_sid,
            "-s",
            &mirror_name,
            "-P",
            "-F",
            "#{session_id}",
        ]),
    ]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("tmux-deck _watch: {e}");
            return 1;
        }
    };
    if !res.status.success() {
        eprintln!("tmux-deck _watch: target session {target_sid} unavailable");
        return 1;
    }
    let mirror_sid = String::from_utf8_lossy(&res.stdout)
        .lines()
        .last()
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_session_id(&mirror_sid) {
        eprintln!("tmux-deck _watch: unexpected mirror session id: {mirror_sid:?}");
        return 1;
    }

    let _ = tm.chain(&[
        svec(&["set-option", "-q", "-t", &mirror_sid, "status", "off"]),
        svec(&[
            "set-option",
            "-q",
            "-t",
            &mirror_sid,
            "@fleet_mirror_session",
            "1",
        ]),
        svec(&[
            "set-hook",
            "-t",
            &mirror_sid,
            "client-attached[80]",
            "set-option -q destroy-unattached on",
        ]),
    ]);

    let mut exec_cmd = tm.base_command();
    exec_cmd.env_remove("TMUX").env_remove("TMUX_PANE").args([
        "attach-session",
        "-r",
        "-f",
        "read-only,ignore-size",
        "-t",
        &mirror_sid,
    ]);
    let err = exec_cmd.exec();
    eprintln!("tmux-deck _watch: exec failed: {err}");
    1
}

struct PaneMeta {
    session_id: String,
    window_id: String,
    session_windows: String,
    window_panes: String,
    cmd: String,
    dir: String,
    seat: String,
    mirror_target: String,
}

fn pane_meta(tm: &TmuxClient, pane: &str) -> Option<PaneMeta> {
    let fmt = [
        "#{session_id}",
        "#{window_id}",
        "#{session_windows}",
        "#{window_panes}",
        "#{pane_current_command}",
        "#{b:pane_current_path}",
        "#{@seat_name}",
        "#{@mirror_target}",
    ]
    .join("\t");
    let out = tm.run(&["display-message", "-p", "-t", pane, &fmt]).ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.trim_end_matches(&['\r', '\n'][..]);
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() != 8 {
        return None;
    }
    Some(PaneMeta {
        session_id: parts[0].to_string(),
        window_id: parts[1].to_string(),
        session_windows: parts[2].to_string(),
        window_panes: parts[3].to_string(),
        cmd: parts[4].to_string(),
        dir: parts[5].to_string(),
        seat: parts[6].to_string(),
        mirror_target: parts[7].to_string(),
    })
}

fn derive_solo_label(meta: &PaneMeta) -> String {
    let cmd = if is_semver(&meta.cmd) {
        "claude"
    } else {
        meta.cmd.as_str()
    };
    let raw = if !meta.seat.is_empty() {
        meta.seat.clone()
    } else if !cmd.is_empty() && !meta.dir.is_empty() {
        format!("{cmd}:{}", meta.dir)
    } else if !cmd.is_empty() {
        cmd.to_string()
    } else {
        "solo".to_string()
    };
    let clean = sanitize_label(&raw, 48);
    if clean.is_empty() {
        "solo".to_string()
    } else {
        clean
    }
}

fn tag_mirror_pane(
    tm: &TmuxClient,
    pane_id: &str,
    target_sid: &str,
    title: &str,
    source_pane: &str,
) {
    let pane_title = format!("{} [live]", sanitize_label(title, 32));
    let mut cmds = vec![
        svec(&[
            "set-option",
            "-pq",
            "-t",
            pane_id,
            "@mirror_target",
            target_sid,
        ]),
        svec(&["select-pane", "-t", pane_id, "-T", &pane_title]),
    ];
    if !source_pane.is_empty() {
        cmds.insert(
            1,
            svec(&[
                "set-option",
                "-pq",
                "-t",
                pane_id,
                "@mirror_source_pane",
                source_pane,
            ]),
        );
    }
    let _ = tm.chain(&cmds);
}

pub fn cmd_popout(
    tm: &TmuxClient,
    pane: &str,
    client: &str,
    mirror: bool,
    stay: bool,
    print_only: bool,
) -> i32 {
    let (pane, client_tty) = tm.resolve_pane_and_client(pane, client);
    if pane.is_empty() {
        tm.say("popout: no target pane", &client_tty);
        return 1;
    }
    let Some(meta) = pane_meta(tm, &pane) else {
        tm.say(&format!("popout: pane {pane} not found"), &client_tty);
        return 1;
    };

    if is_session_id(&meta.mirror_target) {
        if tm.switch_client(&meta.mirror_target, &client_tty) {
            tm.say(
                &format!("focused solo session ({})", meta.mirror_target),
                &client_tty,
            );
            return 0;
        }
        tm.say("mirror target session no longer exists", &client_tty);
        return 1;
    }

    if meta.session_windows == "1" && meta.window_panes == "1" {
        tm.say("Pane is already solo in this session", &client_tty);
        return 0;
    }

    let key = mint_key();
    let new_name = format!("fleet-solo-{key}");
    let created = match tm.run(&[
        "new-session",
        "-d",
        "-s",
        &new_name,
        "-P",
        "-F",
        "#{session_id}\t#{pane_id}",
        "/bin/sh",
        "-c",
        "sleep 30",
    ]) {
        Ok(o) if o.status.success() => o,
        _ => {
            tm.say("popout: failed to create solo session", &client_tty);
            return 1;
        }
    };
    let created_str = String::from_utf8_lossy(&created.stdout);
    let Some((new_sid, placeholder_pane)) = created_str.trim().split_once('\t') else {
        tm.say("popout: failed to parse solo session", &client_tty);
        return 1;
    };
    let new_sid = new_sid.to_string();
    let placeholder_pane = placeholder_pane.to_string();
    let label = derive_solo_label(&meta);

    let _ = tm.chain(&[
        svec(&["set-option", "-q", "-t", &new_sid, "@fleet_managed", "1"]),
        svec(&[
            "set-option",
            "-q",
            "-t",
            &new_sid,
            "@fleet_session_key",
            &key,
        ]),
        svec(&[
            "set-option",
            "-q",
            "-t",
            &new_sid,
            "@fleet_origin",
            "solo-popout",
        ]),
        svec(&[
            "set-option",
            "-q",
            "-t",
            &new_sid,
            "detach-on-destroy",
            "on",
        ]),
        svec(&["set-option", "-q", "-t", &new_sid, "@fleet_label", &label]),
        svec(&[
            "set-option",
            "-pq",
            "-t",
            &pane,
            "@dock_home_session",
            &meta.session_id,
        ]),
        svec(&[
            "set-option",
            "-pq",
            "-t",
            &pane,
            "@dock_home_window",
            &meta.window_id,
        ]),
    ]);

    let mut mirror_pane = String::new();
    if mirror {
        if let Ok(wcmd) = watch_command(tm, &new_sid) {
            let mut sp_args = svec(&[
                "split-window",
                "-d",
                "-h",
                "-t",
                &pane,
                "-P",
                "-F",
                "#{pane_id}",
            ]);
            sp_args.extend(wcmd);
            if let Ok(sp) = tm.run_owned(&sp_args) {
                if sp.status.success() {
                    if let Some(mp) = String::from_utf8_lossy(&sp.stdout).lines().next() {
                        let mp = mp.trim();
                        if !mp.is_empty() {
                            mirror_pane = mp.to_string();
                            tag_mirror_pane(tm, &mirror_pane, &new_sid, &label, &pane);
                        }
                    }
                }
            }
        }
    }

    let moved_ok = tm
        .run(&["join-pane", "-d", "-s", &pane, "-t", &placeholder_pane])
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !moved_ok {
        if !mirror_pane.is_empty() {
            let _ = tm.run(&["kill-pane", "-t", &mirror_pane]);
        }
        let _ = tm.run(&["kill-session", "-t", &new_sid]);
        tm.say(&format!("popout: failed to move pane {pane}"), &client_tty);
        return 1;
    }

    let mut finish = vec![svec(&["kill-pane", "-t", &placeholder_pane])];
    if !stay {
        finish.push(if client_tty.is_empty() {
            svec(&["switch-client", "-t", &new_sid])
        } else {
            svec(&["switch-client", "-c", &client_tty, "-t", &new_sid])
        });
    }
    let _ = tm.chain(&finish);
    if print_only {
        println!("{new_sid}\t{label}");
    }
    let suffix = if mirror_pane.is_empty() {
        ""
    } else {
        " (live mirror kept in split)"
    };
    tm.say(&format!("solo session: {label}{suffix}"), &client_tty);
    0
}

pub fn cmd_dock(tm: &TmuxClient, pane: &str, client: &str) -> i32 {
    let (pane, client_tty) = tm.resolve_pane_and_client(pane, client);
    if pane.is_empty() {
        tm.say("dock: no target pane", &client_tty);
        return 1;
    }
    let out = match tm.run(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{session_id}\t#{@dock_home_session}\t#{@dock_home_window}",
    ]) {
        Ok(o) if o.status.success() => o,
        _ => {
            tm.say("dock: could not read pane state", &client_tty);
            return 1;
        }
    };
    let line = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = line
        .trim_end_matches(&['\r', '\n'][..])
        .split('\t')
        .collect();
    if parts.len() != 3 {
        tm.say("dock: could not read pane state", &client_tty);
        return 1;
    }
    let (cur_sid, home_sid, home_wid) = (parts[0], parts[1], parts[2]);
    if home_sid.is_empty() || home_wid.is_empty() {
        tm.say(
            "Pane has no recorded home grid/split to dock back into",
            &client_tty,
        );
        return 0;
    }

    let lp = match tm.run(&[
        "list-panes",
        "-t",
        home_wid,
        "-F",
        "#{pane_id}\t#{@mirror_source_pane}\t#{@mirror_target}",
    ]) {
        Ok(o) if o.status.success() => o,
        _ => {
            tm.say("Home split/grid window no longer exists", &client_tty);
            return 1;
        }
    };

    let mut mirror_pane = String::new();
    let mut fallback_pane = String::new();
    for ln in String::from_utf8_lossy(&lp.stdout).lines() {
        let cols: Vec<&str> = ln.split('\t').collect();
        if cols.len() != 3 {
            continue;
        }
        if fallback_pane.is_empty() {
            fallback_pane = cols[0].to_string();
        }
        if cols[1] == pane || (!cols[2].is_empty() && cols[2] == cur_sid) {
            mirror_pane = cols[0].to_string();
            break;
        }
    }
    let anchor = if !mirror_pane.is_empty() {
        mirror_pane.as_str()
    } else {
        fallback_pane.as_str()
    };
    if anchor.is_empty() {
        tm.say("Home window has no target pane", &client_tty);
        return 1;
    }

    let moved_ok = tm
        .run(&["join-pane", "-d", "-s", &pane, "-t", anchor])
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !moved_ok {
        tm.say("dock: failed to rejoin home window", &client_tty);
        return 1;
    }

    let _ = tm.chain(&[
        svec(&["set-option", "-puq", "-t", &pane, "@dock_home_session"]),
        svec(&["set-option", "-puq", "-t", &pane, "@dock_home_window"]),
        svec(&["select-window", "-t", home_wid]),
        svec(&["select-pane", "-t", &pane]),
    ]);
    if !mirror_pane.is_empty() {
        let _ = tm.run(&["kill-pane", "-t", &mirror_pane]);
    }
    tm.switch_client(home_sid, &client_tty);
    tm.say("Docked pane back into home split/grid", &client_tty);
    0
}

#[derive(Clone)]
struct LiveSession {
    id: String,
    name: String,
    label: String,
    panes: String,
    state: String,
}

fn list_live_sessions(tm: &TmuxClient) -> Vec<LiveSession> {
    let fmt = [
        "#{session_id}",
        "#{session_name}",
        "#{?@fleet_label,#{@fleet_label},#{s/^fleet-(claude|codex|pi|agy|hermes)-//;s/-GUY.*//:session_name}}",
        "#{@fleet_machines}",
        "#{@fleet_machines_view}",
        "#{@fleet_mirror_session}",
        "#{@fleet_grid}",
        "#{window_panes}",
        "#{@agent_state}",
    ]
    .join("\t");
    let Ok(out) = tm.run(&["list-sessions", "-F", &fmt]) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut sessions = Vec::new();
    for ln in String::from_utf8_lossy(&out.stdout).lines() {
        let p: Vec<&str> = ln.split('\t').collect();
        if p.len() != 9 {
            continue;
        }
        if p[3] == "1" || p[4] == "1" || p[5] == "1" || p[6] == "1" {
            continue;
        }
        sessions.push(LiveSession {
            id: p[0].to_string(),
            name: p[1].to_string(),
            label: if p[2].is_empty() { p[1] } else { p[2] }.to_string(),
            panes: p[7].to_string(),
            state: p[8].to_string(),
        });
    }
    sessions
}

pub fn cmd_grid(
    tm: &TmuxClient,
    sessions_csv: &str,
    name: &str,
    label: &str,
    client: &str,
    print_only: bool,
) -> i32 {
    let (_p, client_tty) = tm.resolve_pane_and_client("", client);
    let live = list_live_sessions(tm);
    let mut targets: Vec<LiveSession> = Vec::new();
    for tok in sessions_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(found) = live.iter().find(|s| s.id == tok || s.name == tok) {
            if !targets.iter().any(|t| t.id == found.id) {
                targets.push(found.clone());
            }
        }
    }
    if targets.is_empty() {
        tm.say("grid: no valid live non-grid sessions matched", &client_tty);
        return 1;
    }

    let key = mint_key();
    let gname = if name.is_empty() {
        format!("fleet-grid-{key}")
    } else {
        sanitize_label(name, 48)
    };
    let glabel = if label.is_empty() {
        format!("grid:{}p", targets.len())
    } else {
        sanitize_label(label, 48)
    };

    let Ok(first_wcmd) = watch_command(tm, &targets[0].id) else {
        tm.say("grid: failed to build mirror command", &client_tty);
        return 1;
    };
    let mut create_args = svec(&[
        "new-session",
        "-d",
        "-x",
        "160",
        "-y",
        "48",
        "-s",
        &gname,
        "-P",
        "-F",
        "#{session_id}\t#{pane_id}",
    ]);
    create_args.extend(first_wcmd);
    let created = match tm.run_owned(&create_args) {
        Ok(o) if o.status.success() => o,
        _ => {
            tm.say("grid: failed to create monitor session", &client_tty);
            return 1;
        }
    };
    let created_str = String::from_utf8_lossy(&created.stdout);
    let Some((gsid, first_pane)) = created_str.trim().split_once('\t') else {
        tm.say("grid: failed to parse monitor session", &client_tty);
        return 1;
    };
    let gsid = gsid.to_string();
    let first_pane = first_pane.to_string();

    let _ = tm.chain(&[
        svec(&["set-option", "-q", "-t", &gsid, "@fleet_managed", "1"]),
        svec(&["set-option", "-q", "-t", &gsid, "@fleet_grid", "1"]),
        svec(&[
            "set-option",
            "-q",
            "-t",
            &gsid,
            "@fleet_origin",
            "tmux-deck-grid",
        ]),
        svec(&["set-option", "-q", "-t", &gsid, "@fleet_label", &glabel]),
    ]);
    tag_mirror_pane(tm, &first_pane, &targets[0].id, &targets[0].label, "");

    let mut created_tiles = 1usize;
    for item in &targets[1..] {
        if let Ok(wcmd) = watch_command(tm, &item.id) {
            let mut sp_args = svec(&["split-window", "-d", "-t", &gsid, "-P", "-F", "#{pane_id}"]);
            sp_args.extend(wcmd);
            if let Ok(sp) = tm.run_owned(&sp_args) {
                if sp.status.success() {
                    if let Some(tp) = String::from_utf8_lossy(&sp.stdout).lines().next() {
                        let tp = tp.trim();
                        if !tp.is_empty() {
                            tag_mirror_pane(tm, tp, &item.id, &item.label, "");
                            created_tiles += 1;
                        }
                    }
                }
            }
        }
        // Tile after every split so tmux never runs out of space on 3x2 / 4x4 grids.
        let _ = tm.run(&["select-layout", "-t", &gsid, "tiled"]);
    }

    if print_only {
        println!("{gsid}\t{gname}\t{created_tiles}");
    } else {
        tm.switch_client(&gsid, &client_tty);
        tm.say(
            &format!(
                "monitor grid ready ({created_tiles} live tiles; use 'Open Solo' on any tile)"
            ),
            &client_tty,
        );
    }
    0
}

pub fn cmd_grid_picker(tm: &TmuxClient, client: &str) -> i32 {
    let (_p, client_tty) = tm.resolve_pane_and_client("", client);
    let Some(fzf) = resolve_fzf() else {
        tm.say("grid-picker: fzf not found", &client_tty);
        return 1;
    };
    let sessions = list_live_sessions(tm);
    if sessions.is_empty() {
        tm.say("grid-picker: no live sessions available", &client_tty);
        return 0;
    }
    let mut input = String::new();
    for s in &sessions {
        let st = if s.state.is_empty() {
            String::new()
        } else {
            format!(" · {}", s.state)
        };
        input.push_str(&format!("{}\t{:<30} ({}p{st})\n", s.id, s.label, s.panes));
    }

    let mut child = match Command::new(fzf)
        .env("FZF_DEFAULT_OPTS", "")
        .env("SHELL", "/bin/sh")
        .args([
            "--multi",
            "--reverse",
            "--border=none",
            "--padding=1,2",
            "--prompt=Grid tiles (Tab multi-select) ❯ ",
            "--header=Tab select sessions (2x2, 3x2, 4x4) · Enter build live monitor grid · Esc cancel",
            "--delimiter=\t",
            "--with-nth=2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return 1,
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    let Ok(out) = child.wait_with_output() else {
        return 1;
    };
    if !out.status.success() {
        return 0;
    }
    let picked: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|ln| ln.split_once('\t').map(|(id, _)| id.to_string()))
        .collect();
    if picked.is_empty() {
        return 0;
    }
    cmd_grid(tm, &picked.join(","), "", "", &client_tty, false)
}

fn reaper_base_args(min_idle: u64, include_named: bool) -> Vec<String> {
    let mut args = vec![
        "--tmux-only".to_string(),
        "--min-idle".to_string(),
        min_idle.to_string(),
        "--keep-last-on-named-server".to_string(),
    ];
    if !include_named {
        args.push("--unnamed-only".to_string());
    }
    args
}

pub fn cmd_reap_idle(min_idle: u64, include_named: bool, apply: bool, as_json: bool) -> i32 {
    let Some(reaper) = resolve_reaper() else {
        eprintln!("tmux-deck: fleet-ghost-reaper not found");
        return 127;
    };
    let mut args = reaper_base_args(min_idle, include_named);
    if apply {
        args.push("--apply".to_string());
    }
    if as_json {
        args.push("--json".to_string());
    }
    Command::new(reaper)
        .args(&args)
        .status()
        .ok()
        .and_then(|s| s.code())
        .unwrap_or(1)
}

/// Extract confirmed `(session_id, session_name)` pairs with `verdict == "reap"` from reaper `--json`.
/// Zero external JSON dependency: parses reaper's structured plan entries cleanly.
fn parse_reap_candidates(json_text: &str) -> (Vec<(String, String)>, usize) {
    let mut candidates = Vec::new();
    let mut skipped_named = 0usize;
    let Some(plan_idx) = json_text.find("\"plan\"") else {
        return (candidates, skipped_named);
    };
    let slice = &json_text[plan_idx..];
    for chunk in slice.split('{').skip(1) {
        let Some(body) = chunk.split('}').next() else {
            continue;
        };
        let verdict = extract_json_str(body, "verdict");
        if verdict.as_deref() == Some("reap") {
            if let (Some(sid), Some(sess)) = (
                extract_json_str(body, "session_id"),
                extract_json_str(body, "session"),
            ) {
                if is_session_id(&sid) && !sess.is_empty() {
                    candidates.push((sid, sess));
                }
            }
        } else if verdict.as_deref() == Some("keep") && body.contains("--unnamed-only") {
            skipped_named += 1;
        }
    }
    (candidates, skipped_named)
}

fn extract_json_str(obj: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let idx = obj.find(&pat)?;
    let rest = &obj[idx + pat.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let after = after.strip_prefix('"')?;
    let mut out = String::new();
    let mut esc = false;
    for ch in after.chars() {
        if esc {
            out.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' {
            esc = true;
            continue;
        }
        if ch == '"' {
            return Some(out);
        }
        out.push(ch);
    }
    None
}

pub fn cmd_reap_idle_prompt(
    tm: &TmuxClient,
    client: &str,
    min_idle: u64,
    include_named: bool,
    yes: bool,
) -> i32 {
    let (_p, client_tty) = tm.resolve_pane_and_client("", client);
    let Some(reaper) = resolve_reaper() else {
        tm.say("hygiene: fleet-ghost-reaper not found", &client_tty);
        return 127;
    };
    let base = reaper_base_args(min_idle, include_named);
    let mut dry_args = base.clone();
    dry_args.push("--json".to_string());
    let Ok(dry) = Command::new(&reaper).args(&dry_args).output() else {
        tm.say("hygiene: could not inspect tmux sessions", &client_tty);
        return 1;
    };
    if !dry.status.success() {
        tm.say("hygiene: could not inspect tmux sessions", &client_tty);
        return dry.status.code().unwrap_or(1);
    }
    let dry_text = String::from_utf8_lossy(&dry.stdout);
    let (candidates, skipped_named) = parse_reap_candidates(&dry_text);
    if candidates.is_empty() {
        let note = if skipped_named > 0 {
            format!(" ({skipped_named} named/labeled blank seat shell(s) kept)")
        } else {
            String::new()
        };
        tm.say(
            &format!("No idle detached shells to close{note}"),
            &client_tty,
        );
        return 0;
    }

    if !yes {
        println!("\x1b[1;36m━━━ Hygiene: Close Idle Detached Shells ━━━\x1b[0m\n");
        println!(
            "Found \x1b[1;33m{}\x1b[0m safe idle detached shell(s) (0 clients, 0 children, no agents):\n",
            candidates.len()
        );
        for (_sid, name) in &candidates {
            println!("  \x1b[36m•\x1b[0m {name}");
        }
        if skipped_named > 0 {
            println!(
                "\n  \x1b[90mKeeping {skipped_named} named/labeled blank seat shell(s).\x1b[0m"
            );
        }
        print!("\nClose these {} idle shell(s)? [y/N] ", candidates.len());
        let _ = io::stdout().flush();
        let mut ans = String::new();
        if io::stdin().read_line(&mut ans).is_err() {
            return 0;
        }
        let ans = ans.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            tm.say("Hygiene cancelled", &client_tty);
            return 0;
        }
    }

    let mut apply_args = base;
    for (sid, name) in &candidates {
        apply_args.push("--only-session".to_string());
        apply_args.push(format!("{sid}={name}"));
    }
    apply_args.push("--apply".to_string());
    apply_args.push("--json".to_string());
    let Ok(res) = Command::new(&reaper).args(&apply_args).output() else {
        tm.say("Hygiene reaper execution failed", &client_tty);
        return 1;
    };
    if !res.status.success() {
        tm.say(
            "Hygiene reaper returned an error; check receipts",
            &client_tty,
        );
        return res.status.code().unwrap_or(1);
    }
    tm.say(
        &format!(
            "Closed up to {} idle detached shell(s) (receipts logged)",
            candidates.len()
        ),
        &client_tty,
    );
    0
}

pub fn cmd_doctor(tm: &TmuxClient) -> i32 {
    println!("tmux-deck {}", env!("CARGO_PKG_VERSION"));
    let tv = tm
        .run(&["-V"])
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let sock_desc = tm
        .socket_path
        .as_deref()
        .or(tm.socket_name.as_deref())
        .unwrap_or("default");
    println!("  tmux:   {} ({tv})", tm.bin.display());
    println!("  socket: {sock_desc}");
    println!(
        "  fzf:    {}",
        resolve_fzf()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing".to_string())
    );
    println!(
        "  reaper: {}",
        resolve_reaper()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "missing".to_string())
    );
    let live = list_live_sessions(tm);
    println!("  live:   {} non-grid session(s)", live.len());
    0
}

fn svec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux::{is_generic_fleet_name, is_semver, sanitize_label};

    #[test]
    fn generic_fleet_name_requires_hex() {
        assert!(is_generic_fleet_name("fleet-6b3138b0-e372"));
        assert!(is_generic_fleet_name("fleet-6b399999-abcd"));
        assert!(!is_generic_fleet_name("fleet-6b399999-last"));
        assert!(!is_generic_fleet_name("fleet-claude-seat-6b3138b0-e372"));
        assert!(!is_generic_fleet_name("anchor"));
    }

    #[test]
    fn sanitize_label_strips_tmux_format_injection() {
        assert_eq!(
            sanitize_label("#(touch /tmp/pwn)abc:def", 48),
            "touch/tmp/pwnabc:def"
        );
        assert_eq!(sanitize_label("agy-right", 48), "agy-right");
        assert!(is_semver("2.1.346"));
        assert!(!is_semver("zsh"));
    }

    #[test]
    fn parse_reap_candidates_extracts_reap_pairs_and_skipped_named() {
        let sample = r#"{
          "plan": [
            {"session": "fleet-6b399999-aaaa", "session_id": "$1", "verdict": "reap", "reasons": ["idle 0m"]},
            {"session": "fleet-claude-seat", "session_id": "$2", "verdict": "keep", "reasons": ["named seat session (--unnamed-only keeps named sessions)"]}
          ]
        }"#;
        let (cands, skipped) = parse_reap_candidates(sample);
        assert_eq!(
            cands,
            vec![("$1".to_string(), "fleet-6b399999-aaaa".to_string())]
        );
        assert_eq!(skipped, 1);
    }
}
