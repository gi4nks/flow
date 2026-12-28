use clap::Parser;

use flow::cli::args::{Cli, Commands, QueueAction};
use flow::cli::config::ConfigAction;

#[test]
fn cli_parses_top_level_profile_override() {
    let cli = Cli::try_parse_from([
        "flow",
        "--profile",
        "agy",
        "--plan-profile",
        "agy",
        "--step-profile",
        "local-fast",
        "test goal",
    ])
    .unwrap();
    assert_eq!(cli.profile.as_deref(), Some("agy"));
    assert_eq!(cli.plan_profile.as_deref(), Some("agy"));
    assert_eq!(cli.step_profile.as_deref(), Some("local-fast"));
    assert_eq!(cli.args, vec!["test goal"]);
}

#[test]
fn cli_parses_resume_dry_run_and_subcommands() {
    let resumed = Cli::try_parse_from(["flow", "--resume", "--max-steps", "3"]).unwrap();
    assert!(resumed.command.is_none());
    assert!(resumed.resume);
    assert_eq!(resumed.max_steps, Some(3));

    let dry = Cli::try_parse_from(["flow", "--dry-run", "check plan"]).unwrap();
    assert!(dry.command.is_none());
    assert!(dry.dry_run);
    assert_eq!(dry.args, vec!["check plan"]);

    let loop_cmd = Cli::try_parse_from(["flow", "loop", "5", "--dry-run"]).unwrap();
    assert!(matches!(
        loop_cmd.command,
        Some(Commands::Loop {
            max_steps: Some(5),
            dry_run: true,
            ..
        })
    ));
}

#[test]
fn cli_parses_enqueue_raw_args_and_queue_subcommands() {
    let enq = Cli::try_parse_from([
        "flow",
        "enqueue",
        "--",
        "--resume",
        "--max-steps",
        "3",
        "--profile",
        "agy",
        "ship feature",
    ])
    .unwrap();
    match enq.command {
        Some(Commands::Enqueue { args, .. }) => {
            assert_eq!(
                args,
                vec![
                    "--resume",
                    "--max-steps",
                    "3",
                    "--profile",
                    "agy",
                    "ship feature"
                ]
            );
        }
        other => panic!("expected Enqueue, got {other:?}"),
    }

    let enq_help = Cli::try_parse_from(["flow", "enqueue", "--", "--help"]).unwrap();
    match enq_help.command {
        Some(Commands::Enqueue { args, .. }) => assert_eq!(args, vec!["--help"]),
        other => panic!("expected Enqueue, got {other:?}"),
    }

    let q_list = Cli::try_parse_from(["flow", "queue"]).unwrap();
    assert!(matches!(
        q_list.command,
        Some(Commands::Queue { action: None, .. })
    ));

    let q_cancel = Cli::try_parse_from(["flow", "queue", "cancel", "7"]).unwrap();
    assert!(matches!(
        q_cancel.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Cancel { id: 7 }),
            ..
        })
    ));

    let q_retry = Cli::try_parse_from(["flow", "queue", "retry", "7"]).unwrap();
    assert!(matches!(
        q_retry.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Retry { id: 7 }),
            ..
        })
    ));

    let q_run = Cli::try_parse_from([
        "flow",
        "queue",
        "run",
        "--watch",
        "--stop-on-fail",
        "--quiet",
    ])
    .unwrap();
    assert!(matches!(
        q_run.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Run {
                watch: true,
                stop_on_fail: true,
                quiet: true,
                job_timeout: 0,
                slots: 1
            }),
            ..
        })
    ));

    let q_run_default = Cli::try_parse_from(["flow", "queue", "run"]).unwrap();
    assert!(matches!(
        q_run_default.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Run {
                watch: false,
                stop_on_fail: false,
                quiet: false,
                job_timeout: 0,
                slots: 1
            }),
            ..
        })
    ));

    let q_run_timeout =
        Cli::try_parse_from(["flow", "queue", "run", "--job-timeout", "5"]).unwrap();
    assert!(matches!(
        q_run_timeout.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Run { job_timeout: 5, .. }),
            ..
        })
    ));
}

#[test]
fn cli_parses_enqueue_dependency_flags_and_graph_submission() {
    let enq = Cli::try_parse_from([
        "flow",
        "enqueue",
        "--label",
        "ship",
        "--after",
        "1,base",
        "--",
        "--resume",
        "ship feature",
    ])
    .unwrap();
    match enq.command {
        Some(Commands::Enqueue {
            label,
            after,
            graph,
            allow_root,
            args,
        }) => {
            assert_eq!(label.as_deref(), Some("ship"));
            assert_eq!(after.as_deref(), Some("1,base"));
            assert!(graph.is_none());
            assert!(allow_root.is_empty());
            assert_eq!(args, vec!["--resume", "ship feature"]);
        }
        other => panic!("expected Enqueue, got {other:?}"),
    }

    let enq_graph = Cli::try_parse_from(["flow", "enqueue", "--graph", "plan.json"]).unwrap();
    match enq_graph.command {
        Some(Commands::Enqueue {
            label,
            after,
            graph,
            allow_root,
            args,
        }) => {
            assert!(label.is_none());
            assert!(after.is_none());
            assert_eq!(graph.as_deref(), Some(std::path::Path::new("plan.json")));
            assert!(allow_root.is_empty());
            assert!(args.is_empty());
        }
        other => panic!("expected Enqueue, got {other:?}"),
    }

    let enq_graph_roots = Cli::try_parse_from([
        "flow",
        "enqueue",
        "--graph",
        "plan.json",
        "--allow-root",
        "/srv/data/Projects/github/gi4nks",
        "--allow-root",
        "/tmp/opencode",
    ])
    .unwrap();
    match enq_graph_roots.command {
        Some(Commands::Enqueue { allow_root, .. }) => assert_eq!(
            allow_root,
            vec![
                std::path::PathBuf::from("/srv/data/Projects/github/gi4nks"),
                std::path::PathBuf::from("/tmp/opencode"),
            ]
        ),
        other => panic!("expected Enqueue, got {other:?}"),
    }

    assert!(
        Cli::try_parse_from(["flow", "enqueue", "--graph", "plan.json", "--label", "x"]).is_err()
    );
    assert!(
        Cli::try_parse_from(["flow", "enqueue", "--label", "x", "--graph", "plan.json"]).is_err()
    );

    let q_graph = Cli::try_parse_from(["flow", "queue", "graph", "plan.json", "--json"]).unwrap();
    assert!(matches!(
        q_graph.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Graph { json: true, .. }),
            ..
        })
    ));
    match q_graph.command {
        Some(Commands::Queue {
            action: Some(QueueAction::Graph {
                plan, allow_root, ..
            }),
            ..
        }) => {
            assert_eq!(plan, std::path::PathBuf::from("plan.json"));
            assert!(allow_root.is_empty());
        }
        other => panic!("expected QueueAction::Graph, got {other:?}"),
    }

    let q_graph_default = Cli::try_parse_from(["flow", "queue", "graph", "plan.json"]).unwrap();
    assert!(matches!(
        q_graph_default.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Graph {
                json: false,
                allow_root,
                ..
            }),
            ..
        }) if allow_root.is_empty()
    ));

    let q_graph_roots = Cli::try_parse_from([
        "flow",
        "queue",
        "graph",
        "plan.json",
        "--allow-root",
        "/srv/data/Projects/github/gi4nks",
        "--allow-root",
        "/tmp/opencode",
    ])
    .unwrap();
    match q_graph_roots.command {
        Some(Commands::Queue {
            action: Some(QueueAction::Graph { allow_root, .. }),
            ..
        }) => assert_eq!(
            allow_root,
            vec![
                std::path::PathBuf::from("/srv/data/Projects/github/gi4nks"),
                std::path::PathBuf::from("/tmp/opencode"),
            ]
        ),
        other => panic!("expected QueueAction::Graph, got {other:?}"),
    }
}

#[test]
fn cli_parses_queue_run_slots() {
    let q_slots = Cli::try_parse_from(["flow", "queue", "run", "--slots", "4"]).unwrap();
    assert!(matches!(
        q_slots.command,
        Some(Commands::Queue {
            action: Some(QueueAction::Run { slots: 4, .. }),
            ..
        })
    ));

    for invalid in ["0", "5"] {
        let err = Cli::try_parse_from(["flow", "queue", "run", "--slots", invalid])
            .expect_err("--slots outside 1..=4 must be rejected");
        let message = err.to_string();
        assert!(
            message.contains("--slots must be between 1 and 4"),
            "unexpected error for --slots {invalid}: {message}"
        );
        assert!(
            message.contains("usage:"),
            "error should include usage for --slots {invalid}: {message}"
        );
    }
}

#[test]
fn cli_parses_json_read_flags() {
    let q = Cli::try_parse_from(["flow", "queue", "--json"]).unwrap();
    assert!(matches!(
        q.command,
        Some(Commands::Queue { json: true, .. })
    ));

    let q_list = Cli::try_parse_from(["flow", "queue", "list", "--json"]).unwrap();
    assert!(matches!(
        q_list.command,
        Some(Commands::Queue {
            action: Some(QueueAction::List { json: true, .. }),
            ..
        })
    ));

    let hist = Cli::try_parse_from(["flow", "history", "--json"]).unwrap();
    assert!(matches!(
        hist.command,
        Some(Commands::History { json: true })
    ));

    let cfg = Cli::try_parse_from(["flow", "config", "show", "--json"]).unwrap();
    assert!(matches!(
        cfg.command,
        Some(Commands::Config {
            action: Some(ConfigAction::Show { json: true, .. })
        })
    ));

    let stats = Cli::try_parse_from(["flow", "stats", "--json"]).unwrap();
    assert!(matches!(
        stats.command,
        Some(Commands::Stats {
            days: 30,
            json: true
        })
    ));
}

#[test]
fn cli_parses_stats_days_and_rejects_invalid_values() {
    let default = Cli::try_parse_from(["flow", "stats"]).unwrap();
    assert!(matches!(
        default.command,
        Some(Commands::Stats {
            days: 30,
            json: false
        })
    ));

    let custom = Cli::try_parse_from(["flow", "stats", "--days", "7", "--json"]).unwrap();
    assert!(matches!(
        custom.command,
        Some(Commands::Stats {
            days: 7,
            json: true
        })
    ));

    for invalid in ["0", "-1", "-30", "abc", "1.5"] {
        let err = Cli::try_parse_from(["flow", "stats", "--days", invalid])
            .expect_err("--days must be a positive integer");
        let message = err.to_string();
        assert!(
            message.contains("--days must be > 0"),
            "unexpected error for --days {invalid}: {message}"
        );
    }
}

#[test]
fn cli_parses_analyze_graph() {
    let default = Cli::try_parse_from(["flow", "analyze", "map repo dependencies"]).unwrap();
    match default.command {
        Some(Commands::Analyze {
            query,
            out,
            profile,
            graph,
            max_turns,
        }) => {
            assert_eq!(query, "map repo dependencies");
            assert!(out.is_none());
            assert!(profile.is_none());
            assert!(!graph);
            assert!(max_turns.is_none());
        }
        other => panic!("expected Analyze, got {other:?}"),
    }

    let with_graph = Cli::try_parse_from([
        "flow",
        "analyze",
        "plan cross-repo rollout",
        "--graph",
        "--out",
        "graph.json",
        "--profile",
        "agy",
        "--max-turns",
        "6",
    ])
    .unwrap();
    match with_graph.command {
        Some(Commands::Analyze {
            query,
            out,
            profile,
            graph,
            max_turns,
        }) => {
            assert_eq!(query, "plan cross-repo rollout");
            assert_eq!(out.as_deref(), Some(std::path::Path::new("graph.json")));
            assert_eq!(profile.as_deref(), Some("agy"));
            assert!(graph);
            assert_eq!(max_turns, Some(6));
        }
        other => panic!("expected Analyze, got {other:?}"),
    }
}
