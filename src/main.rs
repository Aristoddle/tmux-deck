mod tmux;
mod workspace;

use std::env;
use std::process;
use tmux::TmuxClient;

const USAGE: &str = "\
tmux-deck — zero-dependency Rust tmux workspace engine

USAGE:
  tmux-deck adopt-or-create [--pane %ID] [--client TTY] [--cwd DIR] [--no-adopt] [--print-only]
  tmux-deck popout          [--pane %ID] [--client TTY] [--mirror] [--stay] [--print-only]
  tmux-deck open-tile-solo  [--pane %ID] [--client TTY] [--print-only]
  tmux-deck dock            [--pane %ID] [--client TTY]
  tmux-deck grid            --sessions SID1,SID2,... [--name NAME] [--label LABEL] [--client TTY] [--print-only]
  tmux-deck grid-picker     [--client TTY]
  tmux-deck reap-idle       [--min-idle SECS] [--include-named] [--apply] [--json]
  tmux-deck reap-idle-prompt [--client TTY] [--min-idle SECS] [--include-named] [--yes]
  tmux-deck doctor
  tmux-deck --self-test | --version | -V | --help | -h";

fn next_arg(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn run() -> i32 {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{USAGE}");
        return 0;
    }
    if matches!(args[0].as_str(), "-V" | "--version" | "version") {
        println!("tmux-deck {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args[0] == "--self-test" {
        assert!(tmux::is_generic_fleet_name("fleet-6b399999-abcd"));
        assert!(!tmux::is_generic_fleet_name("fleet-6b399999-last"));
        assert_eq!(tmux::sanitize_label("#(evil)ok-1", 32), "evilok-1");
        println!("tmux-deck self-test ok");
        return 0;
    }

    let sub = args[0].as_str();
    let rest = &args[1..];

    if sub == "reap-idle" {
        let (mut min_idle, mut include_named, mut apply, mut as_json) = (0u64, false, false, false);
        let mut i = 0;
        while i < rest.len() {
            match rest[i].as_str() {
                "--apply" => apply = true,
                "--json" => as_json = true,
                "--include-named" => include_named = true,
                "--min-idle" => match next_arg(rest, &mut i, "--min-idle").and_then(|v| {
                    v.parse::<u64>()
                        .map_err(|_| format!("invalid --min-idle: {v:?}"))
                }) {
                    Ok(v) => min_idle = v,
                    Err(e) => {
                        eprintln!("tmux-deck: {e}");
                        return 2;
                    }
                },
                other => {
                    eprintln!("tmux-deck reap-idle: unknown arg {other:?}");
                    return 2;
                }
            }
            i += 1;
        }
        return workspace::cmd_reap_idle(min_idle, include_named, apply, as_json);
    }

    let tm = match TmuxClient::from_env() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("tmux-deck: {e}");
            return 1;
        }
    };

    match sub {
        "doctor" => workspace::cmd_doctor(&tm),
        "_watch" => {
            let Some(target) = rest.first() else {
                eprintln!("tmux-deck _watch: target session ID required");
                return 2;
            };
            workspace::cmd_watch(&tm, target)
        }
        "adopt-or-create" => {
            let (mut pane, mut client, mut cwd) = (String::new(), String::new(), String::new());
            let (mut no_adopt, mut print_only) = (false, false);
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--pane" => match next_arg(rest, &mut i, "--pane") {
                        Ok(v) => pane = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--cwd" => match next_arg(rest, &mut i, "--cwd") {
                        Ok(v) => cwd = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--no-adopt" => no_adopt = true,
                    "--print-only" => print_only = true,
                    other => {
                        eprintln!("tmux-deck adopt-or-create: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            workspace::cmd_adopt_or_create(&tm, &pane, &client, &cwd, no_adopt, print_only)
        }
        "popout" | "open-tile-solo" => {
            let (mut pane, mut client) = (String::new(), String::new());
            let mut mirror = sub == "open-tile-solo";
            let (mut stay, mut print_only) = (false, false);
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--pane" => match next_arg(rest, &mut i, "--pane") {
                        Ok(v) => pane = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--mirror" => mirror = true,
                    "--stay" => stay = true,
                    "--print-only" => print_only = true,
                    other => {
                        eprintln!("tmux-deck {sub}: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            workspace::cmd_popout(&tm, &pane, &client, mirror, stay, print_only)
        }
        "dock" => {
            let (mut pane, mut client) = (String::new(), String::new());
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--pane" => match next_arg(rest, &mut i, "--pane") {
                        Ok(v) => pane = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    other => {
                        eprintln!("tmux-deck dock: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            workspace::cmd_dock(&tm, &pane, &client)
        }
        "grid" => {
            let (mut sessions, mut name, mut label, mut client) =
                (String::new(), String::new(), String::new(), String::new());
            let mut print_only = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--sessions" => match next_arg(rest, &mut i, "--sessions") {
                        Ok(v) => sessions = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--name" => match next_arg(rest, &mut i, "--name") {
                        Ok(v) => name = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--label" => match next_arg(rest, &mut i, "--label") {
                        Ok(v) => label = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--print-only" => print_only = true,
                    other => {
                        eprintln!("tmux-deck grid: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            if sessions.is_empty() {
                eprintln!("tmux-deck grid: --sessions is required");
                return 2;
            }
            workspace::cmd_grid(&tm, &sessions, &name, &label, &client, print_only)
        }
        "grid-picker" => {
            let mut client = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    other => {
                        eprintln!("tmux-deck grid-picker: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            workspace::cmd_grid_picker(&tm, &client)
        }
        "reap-idle-prompt" => {
            let mut client = String::new();
            let (mut min_idle, mut include_named, mut yes) = (0u64, false, false);
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--client" => match next_arg(rest, &mut i, "--client") {
                        Ok(v) => client = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--min-idle" => match next_arg(rest, &mut i, "--min-idle").and_then(|v| {
                        v.parse::<u64>()
                            .map_err(|_| format!("invalid --min-idle: {v:?}"))
                    }) {
                        Ok(v) => min_idle = v,
                        Err(e) => {
                            eprintln!("tmux-deck: {e}");
                            return 2;
                        }
                    },
                    "--include-named" => include_named = true,
                    "--yes" => yes = true,
                    other => {
                        eprintln!("tmux-deck reap-idle-prompt: unknown arg {other:?}");
                        return 2;
                    }
                }
                i += 1;
            }
            workspace::cmd_reap_idle_prompt(&tm, &client, min_idle, include_named, yes)
        }
        other => {
            eprintln!("tmux-deck: unknown subcommand {other:?}\n\n{USAGE}");
            2
        }
    }
}

fn main() {
    process::exit(run());
}
