//! End to end: the built binary over temp data roots. The `chart` fixture's output is
//! `docs/data/chart.json`, the sample the docs page draws; every daemon a test starts is killed
//! when its guard drops.

// the binary's dependencies, unused by the suite
use hotswap as _;
use signal_hook as _;

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};
    use std::collections::{BTreeMap, BTreeSet};
    use std::error::Error;
    use std::fs::{File, Permissions};
    use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _, symlink};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::CommandExt as _;
    use std::path::PathBuf;
    use std::process::{Child, Command, ExitStatus, Stdio, id};
    use std::sync::OnceLock;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use std::{env, fs, iter, thread};

    /// Recall's corpus: candidates in two banks (one description past 160 characters, a tie on
    /// score broken by date, a remembered trace), and in a third, the grove root's under
    /// `SANDMAN_GROVE=common`, a `user` memory, a pinned one and a `user` trace (the always-set)
    /// and a muted one (nothing); and intentions, never candidates:
    /// two past due, one waiting on an event, one upcoming, one done.
    const CORPUS: [(&str, &str); 15] = [
        (
            "intentions/0a1b2c3d.md",
            "---\ndue: 2026-11-03\ncreated: 2026-11-02T09:00:00Z\nabout: /work/alpha\nsession: @a\nstate: open\n---\n\nRerun the alpha bench on the new box\n",
        ),
        (
            "intentions/2a3b4c5d.md",
            "---\ndue: 2026-11-01\ncreated: 2026-10-30T09:00:00Z\nstate: done\nclosed: 2026-11-01T10:00:00Z\n---\n\nPin the node version\n",
        ),
        (
            "intentions/4e5f6a7b.md",
            "---\nafter: after grove ships\ncreated: 2026-11-04T09:00:00Z\nstate: open\n---\n\nCut sandman over to the rewrite\n",
        ),
        (
            "intentions/6e7f8a9b.md",
            "---\ndue: 2026-11-10\ncreated: 2026-11-06T09:00:00Z\nstate: open\n---\n\nDraft the beta release notes\n",
        ),
        (
            "intentions/8c9d0e1f.md",
            "---\ndue: 2099-01-01\ncreated: 2026-11-06T09:00:00Z\nstate: open\n---\n\nRenew the signing key\n",
        ),
        (
            "memories/-work-alpha/feedback_clock.md",
            "---\nname: Pass a clock in\ndescription: Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\u{e9} clocks lose\ntype: feedback\ncreated: 2026-11-02T00:00:00Z\n---\n\nInject the clock.\n",
        ),
        (
            "memories/-work-alpha/project_vpn.md",
            "---\nid: 1a2b3c4d5e6f\nname: Alpha deploys need the vpn\ndescription: the deploy host is private\ntype: project\ncreated: 2026-11-01T00:00:00Z\nupdated: 2026-11-05T00:00:00Z\n---\n\nConnect first.\n",
        ),
        (
            "memories/-work-alpha/reference_grammar.md",
            "---\nname: The grammar lives in one file\ndescription: src/grammar.pest\ntype: reference\ncreated: 2026-11-01T00:00:00Z\n---\n\nOne file.\n",
        ),
        (
            "memories/-work-beta/feedback_tie.md",
            "---\nname: Beta ties break by date\ndescription: newer first\ntype: feedback\ncreated: 2026-11-04T00:00:00Z\n---\n\nNewer first.\n",
        ),
        (
            "memories/-work-beta/project_node.md",
            "---\nname: Beta pins its node version\ndescription: node 22 from mise\ntype: project\ncreated: 2026-11-01T00:00:00Z\n---\n\nmise use node 22.\n",
        ),
        (
            "memories/common/feedback_muted.md",
            "---\nname: Muted\ndescription: never a candidate\ntype: feedback\nrecall: mute\n---\n\nMuted.\n",
        ),
        (
            "memories/common/project_pinned.md",
            "---\nname: Pinned\ndescription: always sent\ntype: project\nrecall: pin\n---\n\nPinned.\n",
        ),
        (
            "memories/common/user_short.md",
            "---\nname: Prefers short replies\ndescription: lead with the result\ntype: user\n---\n\nShort.\n",
        ),
        (
            "traces/-work-beta/feedback_retry.md",
            "---\nname: Beta retries back off twice\ndescription: a failed beta deploy retries twice, then stops\ntype: feedback\ncreated: 2026-11-06T00:00:00Z\nsession: @a\nsource: remember 2026-11-06T00:00:00Z \u{b7} @a\n---\n\nTwice, then stop.\n",
        ),
        (
            "traces/common/user_terse.md",
            "---\nname: Writes terse commits\ndescription: one line, present tense\ntype: user\ncreated: 2026-11-06T00:00:00Z\nsource: remember 2026-11-06T00:00:00Z \u{b7} -\n---\n\nTerse.\n",
        ),
    ];
    /// Recall's bound in ms wherever a test names none, a seed's and a pull's: an hour, so no pass
    /// races it. A pass forks a process per model request, and on a starved Mac those alone
    /// outran a 2 s bound (2026-12-24): what a stage answers is a test's subject, how fast never
    /// is. A test of the bound names its own, under a fake that never answers inside it.
    const HOUR: &str = "3600000";
    /// Session ids for the fixture: `5a000000-0000-4000-8000-00000000000<letter>`.
    const ID: &str = "5a000000-0000-4000-8000-00000000000";
    /// The binary's release (a checkout's: the crate version) and build, as `version` prints it.
    const VERSION: &str = concat!(env!("SANDMAN_RELEASE"), "-", env!("SANDMAN_BUILD"));
    /// A test's fallible outcome.
    type Outcome = Result<(), Box<dyn Error>>;

    /// A running `sandman serve`, killed and reaped when it drops.
    struct Daemon(Child);

    impl Drop for Daemon {
        fn drop(&mut self) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    /// `kill <signal> -- <pid>`: whether the signal was delivered (`--`: procps 4.0.4 answers the
    /// opposite for a group, `-<pgid>`, without it).
    fn kill(signal: &str, pid: &str) -> io::Result<bool> {
        Ok(Command::new("kill")
            .args([signal, "--", pid])
            .stderr(Stdio::null())
            .status()?
            .success())
    }

    /// `request` to the daemon over `root`, and its whole reply.
    fn ask(root: &str, request: &str) -> io::Result<String> {
        let mut stream = UnixStream::connect(format!("{root}/run/serve.sock"))?;
        stream.write_all(request.as_bytes())?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply).map(|_| reply)
    }

    /// `sandman args` with `envs` in place of `HOME` and the `SANDMAN_*` vars; no `sandman-infer`
    /// child, and no socket answers unless a test fakes one (`stub`); Jev is curl, and the
    /// first on `PATH` refuses (exit 7) unless a test names its own (`stub`); recall's bound `HOUR`.
    fn command(envs: &[(&str, &str)], args: &[&str]) -> Command {
        static REFUSE: OnceLock<String> = OnceLock::new();
        let bin = REFUSE.get_or_init(|| {
            let dir = env::temp_dir().join(format!("sandman-refuse-{}", id()));
            drop(fs::create_dir_all(&dir));
            drop(fs::write(dir.join("curl"), "#!/bin/sh\nexit 7\n"));
            drop(fs::set_permissions(
                dir.join("curl"),
                Permissions::from_mode(0o755),
            ));
            format!("{}:{}", dir.display(), env::var("PATH").unwrap_or_default())
        });
        let mut command = Command::new(env!("CARGO_BIN_EXE_sandman"));
        let _: &mut Command = command
            .args(args)
            // not env_clear: llvm-cov reaches the child through LLVM_PROFILE_FILE
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_MEMORY_PIPELINE")
            .env_remove("HOME")
            .env_remove("SANDMAN_CLAUDE_TOKEN_FILE")
            .env_remove("SANDMAN_MACHINE")
            .env_remove("SANDMAN_NO_TAKE")
            .env_remove("SANDMAN_ROOT")
            .env_remove("TYPESAFE_API_KEY")
            .env("PATH", bin)
            .env("SANDMAN_INFER", "")
            .env("SANDMAN_RECALL_MS", HOUR)
            .env("SANDMAN_SEED_MS", HOUR)
            .envs(envs.iter().copied());
        command
    }

    /// `date -u` with `args`, trimmed; a failed `date` is an error, never an empty stamp.
    fn date(args: &[&str]) -> Result<String, Box<dyn Error>> {
        let out = Command::new("date").arg("-u").args(args).output()?;
        out.status.success().then_some(()).ok_or("date failed")?;
        Ok(String::from_utf8(out.stdout)?.trim().to_owned())
    }

    /// Writes each `(path, text)` under `dir`, `@` in either standing for the fixture's id prefix.
    fn plant(dir: &str, files: &[(&str, &str)]) -> Outcome {
        for &(path, text) in files {
            let file = PathBuf::from(dir).join(path.replace('@', ID));
            fs::create_dir_all(file.parent().ok_or("parent")?)?;
            fs::write(file, text.replace('@', ID))?;
        }
        Ok(())
    }

    /// Every line of `root`'s ledger, `at` as `A` and `ms` as 0, newline-joined.
    fn ledger(root: &str) -> Result<String, Box<dyn Error>> {
        let mut lines = Vec::new();
        for day in fs::read_dir(format!("{root}/ledger"))?.flatten() {
            for month in fs::read_dir(day.path())?.flatten() {
                for file in fs::read_dir(month.path())?.flatten() {
                    for line in fs::read_to_string(file.path())?.lines() {
                        let mut entry: Value = serde_json::from_str(line)?;
                        entry["at"] = "A".into();
                        if entry.get("ms").is_some() {
                            entry["ms"] = 0u8.into();
                        }
                        lines.push(entry.to_string());
                    }
                }
            }
        }
        Ok(lines.join("\n"))
    }

    /// `text` with each `id: <12 lowercase hex>` line's id as `<id>`: a minted id, checked for its
    /// shape; any other stays, to fail the comparison.
    fn masked(text: &str) -> String {
        text.split_inclusive('\n')
            .map(|line| {
                let id = line.strip_prefix("id: ").map_or("", str::trim_end);
                if id.len() == 12
                    && id
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                {
                    "id: <id>\n"
                } else {
                    line
                }
            })
            .collect()
    }

    /// `Err` showing both sides unless `got == want`.
    fn same(got: &str, want: &str) -> Outcome {
        if got == want {
            Ok(())
        } else {
            Err(format!("got:\n{got}\nwant:\n{want}").into())
        }
    }

    /// `command(envs, args)`, `stdin` piped in: its exit code, a newline, its stdout, then its
    /// stderr.
    fn sandman(
        envs: &[(&str, &str)],
        args: &[&str],
        stdin: &str,
    ) -> Result<String, Box<dyn Error>> {
        ran(&mut command(envs, args), stdin)
    }

    /// `command` run, `stdin` piped in: its exit code, a newline, its stdout, then its stderr.
    fn ran(command: &mut Command, stdin: &str) -> Result<String, Box<dyn Error>> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("stdin")?
            .write_all(stdin.as_bytes())?;
        let out = child.wait_with_output()?;
        Ok(format!(
            "{}\n{}{}",
            out.status.code().unwrap_or_default(),
            String::from_utf8(out.stdout)?,
            String::from_utf8(out.stderr)?
        ))
    }

    /// `sandman serve` over `root` with `envs` beside it (a model command never a real one, no
    /// weekly review unless a test lowers its evidence floor), and the health line it prints once
    /// ready.
    fn serve(root: &str, envs: &[(&str, &str)]) -> Result<(Daemon, String), Box<dyn Error>> {
        let claude = format!("{root}/claude");
        let mut daemon = Daemon(
            command(
                &[
                    ("CLAUDE_CONFIG_DIR", claude.as_str()),
                    ("SANDMAN_CONSOLIDATOR", "exit 9"),
                    ("SANDMAN_ENCODER", "exit 9"),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_REFLECT_MIN", "1000"),
                    ("SANDMAN_REFLECTOR", "exit 9"),
                    ("SANDMAN_ROOT", root),
                ],
                &["serve"],
            )
            .envs(envs.iter().copied())
            .stdout(Stdio::piped())
            .spawn()?,
        );
        let mut ready = String::new();
        let _: usize =
            BufReader::new(daemon.0.stdout.take().ok_or("stdout")?).read_line(&mut ready)?;
        Ok((daemon, ready))
    }

    /// A stub `curl` in `<root>/bin`, and `PATH` with it first, and a fake `sandman-infer` on
    /// `<root>/run/infer.sock`: each request appended to `<root>/<name>.in` (`jev`, `embed` or
    /// `pplx` by its op), curl's argv to `<name>.argv`, the key variable to
    /// `<name>.env` and Jev's config to `jev.config`; `<root>/<name>.fail`, when present, is sourced
    /// first, the request in `$body`; an embedding is `[clock, deploy, beta, 1]`, each 1 when the
    /// text holds the word, a decision `<root>/answers`. The fake replies with what its script
    /// prints, a connection at a time, each in its own thread.
    fn stub(root: &str) -> Result<String, Box<dyn Error>> {
        let bin = format!("{root}/bin");
        fs::create_dir_all(&bin)?;
        fs::write(
            format!("{bin}/curl"),
            format!(
                r#"#!/bin/sh
printf '%s\n' "$@" > {root}/jev.argv
printf '[%s]' "$SANDMAN_SYSTEMONE_KEY" > {root}/jev.env
case "$*" in *-K*) cat > {root}/jev.config; body=$(cat <&3);; *) body=$(cat);; esac
printf '%s\n' "$body" >> {root}/jev.in
[ -f {root}/jev.fail ] && . {root}/jev.fail
exec cat {root}/answers
"#
            ),
        )?;
        fs::set_permissions(format!("{bin}/curl"), Permissions::from_mode(0o755))?;
        let run = format!("{root}/run");
        fs::create_dir_all(&run)?;
        fs::set_permissions(&run, Permissions::from_mode(0o700))?;
        let listener = UnixListener::bind(format!("{run}/infer.sock"))?;
        let script = format!(
            r#"case $body in '{{"op":"embed"'*) n=embed;; *) n=pplx;; esac
printf '%s\n' "$body" >> {root}/$n.in
printf '%s\n' "$within" >> {root}/within.in
[ -f {root}/$n.fail ] && . {root}/$n.fail
[ $n = embed ] || exec cat {root}/answers
printf '%s\n' "$body" | awk '{{ s = $0; sub(/^\{{"op":"embed","texts":\["/, "", s); sub(/"\]\}}$/, "", s); n = split(s, t, /","/); printf "{{\"embeddings\":["; for (i = 1; i <= n; i++) printf "%s[%d,%d,%d,1]", (i > 1 ? "," : ""), (index(t[i], "clock") > 0), (index(t[i], "deploy") > 0), (index(t[i], "beta") > 0); print "],\"ok\":true}}" }}'
"#
        );
        drop(thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let answer = script.clone();
                drop(thread::spawn(move || -> io::Result<()> {
                    let mut body = String::new();
                    let _: usize = BufReader::new(&conn).read_line(&mut body)?;
                    // the request's last key, how long its sender waits, logged apart: `within.in`
                    let (asked, within) = body
                        .trim_end()
                        .rsplit_once(r#","within":"#)
                        .ok_or_else(|| io::Error::other("a request without `within`"))?;
                    let out = Command::new("sh")
                        .args(["-c", &answer])
                        .env("body", format!("{asked}}}"))
                        .env("within", within.trim_end_matches('}'))
                        .output()?;
                    (&conn).write_all(&out.stdout)
                }));
            }
        }));
        Ok(format!("{bin}:{}", env::var("PATH")?))
    }

    /// A fresh temp dir named for the test, as a string for `SANDMAN_ROOT`.
    fn temp(name: &str) -> Result<String, Box<dyn Error>> {
        let dir = env::temp_dir().join(format!("sandman-{name}-{}", id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir)?;
        Ok(dir.to_str().ok_or("temp path")?.to_owned())
    }

    /// `check`, polled every 10 ms for up to 10 s.
    fn until<F: Fn() -> bool>(check: F) -> Outcome {
        let polled = (0u16..1000).any(|_| {
            check() || {
                thread::sleep(Duration::from_millis(10));
                false
            }
        });
        Ok(polled.then_some(()).ok_or("timed out")?)
    }

    /// `chart` over a fixture of every file kind it reads, and every one it skips, prints
    /// `docs/data/chart.json`.
    #[test]
    fn chart() -> Outcome {
        let root = temp("chart")?;
        let mark = |at: &str, kind: &str, letter: &str, cwd: &str, machine: &str| {
            format!(
                r#"{{"at":"{at}","cwd":"{cwd}","interactive":true,"kind":"{kind}","machine":"{machine}","reason":null,"resume":null,"session":"{ID}{letter}","surface":"cli"}}"#
            )
        };
        let memory = |name: &str, kind: &str, created: &str, source: &str| {
            format!(
                "---\nname: {name}\ndescription: sample\ntype: {kind}\ncreated: {created}\nsource: {source}\n---\n\nsample body\n"
            )
        };
        let pointer = |title: &str, cwd: &str, highlights: &str, dreamed: &str| {
            format!(
                r#"{{"archived":"sample","cwd":"{cwd}","ended":"sample","title":"{title}","highlights":[{highlights}]{dreamed}}}"#
            )
        };
        // an end line with its outcome; one without reads as null
        let ended = |line: String, outcome: &str| {
            line.replacen(
                ",\"kind\"",
                &format!(",\"outcome\":\"{outcome}\",\"kind\""),
                1,
            )
        };
        let marks = [
            mark(
                "2026-11-09T08:05:00Z",
                "start",
                "a",
                "/work/alpha",
                "studio",
            ),
            // interactive: a's true outlasts its reload's false, c's is false, e says nothing
            mark(
                "2026-11-09T08:40:00Z",
                "start",
                "a",
                "/work/reload",
                "studio",
            )
            .replace("true", "false"),
            ended(
                mark("2026-11-09T09:30:00Z", "end", "a", "/work/alpha", "studio"),
                "taken",
            ),
            mark("2026-11-09T10:15:00Z", "start", "b", "/work/beta", "studio"),
            ended(
                mark("2026-11-09T12:40:00Z", "end", "b", "/work/beta", "studio"),
                "held",
            ),
            mark(
                "2026-11-09T14:00:00Z",
                "start",
                "c",
                "/work/alpha",
                "laptop",
            )
            .replace("true", "false"),
            mark("2026-11-09T15:10:00Z", "end", "c", "/work/alpha", "laptop"),
            format!(
                r#"{{"at":"2026-11-09T09:31:00Z","error":"sample","kind":"encode","machine":"studio","outcome":"failed","session":"{ID}a","traces":0}}"#
            ),
            format!(
                r#"{{"at":"2026-11-09T09:40:00Z","kind":"encode","machine":"studio","outcome":"encoded","session":"{ID}a","traces":1}}"#
            ),
            "not json".to_owned(),
            r#"{"kind":"start"}"#.to_owned(),
            // a denied tool call: a guard, never a session's mark
            format!(
                r#"{{"at":"2026-11-09T09:10:00Z","kind":"guard","machine":"studio","rationale":"sample: never force-push","session":"{ID}a","tool":"Bash"}}"#
            ),
        ];
        let files = [
            ("ledger/2026/11/09.jsonl", marks.join("\n")),
            (
                "ledger/2026/11/10.jsonl",
                [
                    ended(
                        mark("2026-11-10T06:00:00Z", "end", "e", "/work/gamma", "laptop"),
                        "gone",
                    ),
                    mark("2026-11-10T07:45:00Z", "start", "d", "/work/beta", "studio"),
                    format!(
                        r#"{{"at":"2026-11-10T07:50:00Z","kind":"guard","machine":"studio","rationale":"sample: ask before deleting","session":"{ID}g","tool":null}}"#
                    ),
                    // strength's evidence: a show; a used verdict by id under an older path; a
                    // wrong verdict before the body it judged, a stale one after
                    format!(
                        r#"{{"at":"2026-11-11T10:00:00Z","file":"-work-alpha/feedback_parser_spans.md","id":null,"kind":"show","machine":"studio","session":"{ID}a"}}"#
                    ),
                    format!(
                        r#"{{"at":"2026-11-12T10:00:00Z","by":"agent","cue":null,"file":"knowledge/launchd/knowledge_old.md","id":"3f9a0c1d2b4e","kind":"rethink","machine":"studio","session":"{ID}d","verdict":"used","why":null}}"#
                    ),
                    format!(
                        r#"{{"at":"2026-11-09T12:00:00Z","by":"agent","cue":null,"file":"-work-beta/project_release.md","id":null,"kind":"rethink","machine":"studio","session":"{ID}b","verdict":"wrong","why":null}}"#
                    ),
                    format!(
                        r#"{{"at":"2026-11-11T12:00:00Z","by":"encode","cue":null,"file":"-work-beta/project_release.md","id":null,"kind":"rethink","machine":"studio","session":"{ID}b","verdict":"stale","why":null}}"#
                    ),
                    // a stale memory pruned, then two pages merged into the labels page
                    r#"{"at":"2026-11-10T04:00:00Z","from":[{"digest":"sample","id":"7a7a7a7a7a7a","path":"-work-beta/project_stale.md","sessions":[]}],"kind":"rewrite","machine":"studio","model":"opus","op":"prune","reason":"sample: superseded","to":null}"#.to_owned(),
                    format!(
                        r#"{{"at":"2026-11-10T05:00:00Z","from":[{{"digest":"sample","id":"0a1b2c3d4e5f","path":"knowledge/launchd/knowledge_old_labels.md","sessions":["{ID}c"]}},{{"digest":"sample","id":"9e8d7c6b5a4f","path":"knowledge/launchd/knowledge_label_rule.md","sessions":["{ID}b"]}}],"kind":"rewrite","machine":"studio","model":"opus","op":"merge","reason":null,"to":{{"id":"3f9a0c1d2b4e","path":"knowledge/launchd/knowledge_labels.md"}}}}"#
                    ),
                    // 2's transcript released: a row from its line alone
                    format!(
                        r#"{{"at":"2026-11-10T08:00:00Z","from":[{{"bytes":1234,"digest":"sample","id":null,"path":".archive/claude/2026/11/01/080000-projects--work-delta-{ID}2.jsonl","sessions":["{ID}2"]}}],"kind":"rewrite","machine":"studio","model":null,"op":"release","reason":null,"to":null}}"#
                    ),
                ]
                .join("\n"),
            ),
            (
                ".archive/claude/2026/11/09/093005-projects--work-alpha-@a.jsonl",
                "\n".repeat(4800),
            ),
            (
                ".archive/claude/2026/11/09/120000-projects--work-beta-@b.jsonl",
                "\n".repeat(900),
            ),
            (
                ".archive/claude/2026/11/09/124002-projects--work-beta-@b.jsonl",
                "\n".repeat(2600),
            ),
            (
                ".archive/claude/2026/11/09/151004-projects--work-alpha-@c.jsonl",
                "\n".repeat(1500),
            ),
            (
                ".archive/claude/2026/11/09/151004-projects--work-alpha-@c-dir/a.jsonl",
                String::new(),
            ),
            (
                ".archive/claude/2026/11/09/12ab56-projects--work-@f.jsonl",
                String::new(),
            ),
            (".archive/claude/2026/11/09/151004-@f.jsonl", String::new()),
            (".archive/claude/2026/11/09/notes.jsonl", String::new()),
            // 1's: no note names it and no story holds it; a tree made by hand is no transcript
            (
                ".archive/claude/2026/11/10/070000-projects--work-delta-@1.jsonl",
                "\n".repeat(300),
            ),
            (
                ".archive/pruned-2026/claude/2026/11/10/070000-projects--work-delta-@3.jsonl",
                String::new(),
            ),
            (
                ".archive/claude/2026/11/10/060001-projects--work-gamma-@e.jsonl",
                "\n".repeat(700),
            ),
            (
                "memories/.recent/@a.json",
                pointer(
                    "sample: tighten the parser",
                    "/work/alpha",
                    "\"x\",\"y\",\"z\"",
                    r#","dreamed":"2026-11-09T22:00:00Z""#,
                ),
            ),
            (
                "memories/.recent/@b.json",
                pointer("sample: draft the release notes", "/work/beta", "\"x\"", ""),
            ),
            ("memories/.recent/@c.json", "[]".to_owned()),
            (
                "memories/.recent/@e.json",
                pointer(
                    "sample: green the gamma suite",
                    "/work/gamma",
                    "",
                    r#","dreamed":"2026-11-10T09:00:00Z""#,
                ),
            ),
            (
                "memories/-work-alpha/feedback_parser_spans.md",
                memory(
                    "Parser errors carry spans",
                    "feedback",
                    "2026-11-09T22:00:00Z",
                    &format!("dream 2026-11-09T22:00:00Z \u{b7} {ID}a \u{b7} minds=opus"),
                ),
            ),
            ("memories/-work-alpha/MEMORY.md", String::new()),
            ("memories/-work-alpha/_draft.md", String::new()),
            ("memories/-work-alpha/notes.txt", String::new()),
            (
                "memories/-work-alpha/reference_grammar.md",
                // remembered without a session: its origin its source
                memory(
                    "The grammar lives in one file",
                    "reference",
                    "2026-11-09T08:40:00Z",
                    "remember 2026-11-09T08:40:00Z",
                )
                .replacen("source:", "origin: hand\nsource:", 1),
            ),
            (
                "memories/-work-beta/loose.md",
                "no frontmatter\n".to_owned(),
            ),
            (
                "memories/-work-beta/project_release.md",
                memory(
                    "Release notes are cut weekly",
                    "project",
                    "2026-11-10T03:00:00Z",
                    "reflect 2026-11-10T03:00:00Z",
                ),
            ),
            (
                "memories/-work-gamma/feedback_clean_tree.md",
                memory(
                    "The gamma suite needs a clean tree",
                    "feedback",
                    "2026-11-10T09:00:00Z",
                    &format!("dream 2026-11-10T09:00:00Z \u{b7} {ID}e \u{b7} minds=opus"),
                ),
            ),
            ("memories/_archive/old.md", String::new()),
            ("memories/TOOLS.md", String::new()),
            (
                "knowledge/launchd/playbook_swap_a_daemon.md",
                memory(
                    "Swap a launchd daemon",
                    "playbook",
                    "2026-11-09T09:45:00Z",
                    &format!("consolidate 2026-11-10T04:00:00Z \u{b7} {ID}a \u{b7} model=opus"),
                ),
            ),
            // provenance past the first stamp: a topic stamp with no session, a backfilled line
            (
                "knowledge/launchd/knowledge_labels.md",
                format!(
                    "---\nid: 3f9a0c1d2b4e\nname: Labels name the project\ntype: knowledge\ncreated: 2026-11-10T05:00:00Z\nsession: {ID}e\nfrom: 9e8d7c6b5a4f 0a1b2c3d4e5f\nsessions: {ID}c {ID}b sample {ID}c\nsource: consolidate 2026-11-10T05:00:00Z \u{b7}  \u{b7} model=opus\n---\n\nsample body\n"
                ),
            ),
            ("knowledge/launchd/MEMORY.md", String::new()),
            (
                "traces/-work-alpha/feedback_sample_spans.md",
                format!(
                    "---\nid: 6c5d4e3f2a1b\nname: Sample: spans\ntype: feedback\ncreated: 2026-11-09T09:40:00Z\nsession: {ID}a\nsource: encode 2026-11-09T09:40:00Z \u{b7} {ID}a \u{b7} model=opus\n---\n\nsample body\n"
                ),
            ),
            (
                "traces/-work-alpha/.feedback_sample_spans.md.1",
                String::new(),
            ),
            // d's live transcript: its `seen`
            ("claude/projects/-work-beta/@d.jsonl", String::new()),
            // intentions: one due, one waiting on an event, one done; a stray file skipped
            (
                "intentions/1f2e3d4c.md",
                format!("---\ndue: 2026-11-12\ncreated: 2026-11-09T09:20:00Z\nabout: /work/alpha\nsession: {ID}a\nstate: open\n---\n\nsample: rerun the alpha bench\n"),
            ),
            (
                "intentions/5b6a7980.md",
                "---\ndue: 2026-11-10\ncreated: 2026-11-09T11:00:00Z\nstate: done\nclosed: 2026-11-10T08:00:00Z\nnote: sample: shipped\n---\n\nsample: draft the beta notes\n".to_owned(),
            ),
            (
                "intentions/9c8b7a6d.md",
                format!("---\nafter: after the beta ships\ncreated: 2026-11-09T12:30:00Z\nsession: {ID}b\nstate: open\n---\n\nsample: cut the release\n"),
            ),
            ("intentions/notes.txt", String::new()),
        ];
        for (path, text) in files {
            let file = PathBuf::from(&root).join(path.replace('@', ID));
            fs::create_dir_all(file.parent().ok_or("parent")?)?;
            fs::write(file, text)?;
        }
        File::open(format!("{root}/claude/projects/-work-beta/{ID}d.jsonl"))?
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_794_299_400))?;
        let want: Value = serde_json::from_str(include_str!("../docs/data/chart.json"))?;
        let claude = format!("{root}/claude");
        let chart = |knob: (&str, &str)| -> Result<Value, Box<dyn Error>> {
            let out = sandman(
                &[
                    ("CLAUDE_CONFIG_DIR", &claude),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", &root),
                    ("SANDMAN_TODAY", "2026-11-14"),
                    knob,
                ],
                &["chart"],
                "",
            )?;
            Ok(serde_json::from_str(
                out.strip_prefix("0\n").ok_or_else(|| out.clone())?,
            )?)
        };
        let mut got = chart(("SANDMAN_ROOT", &root))?;
        got["at"] = want["at"].clone();
        same(&got.to_string(), &want.to_string())?;
        // a knob moves it: the labels page's used verdict weighs nothing
        same(
            &chart(("SANDMAN_USED_WEIGHT", "0"))?["knowledge"][0]["strength"].to_string(),
            "0.906",
        )
    }

    /// `check` reports each note's violations of invariants 1–3 in reader order and writes
    /// nothing, not even a machine id; `--fix` mints ids (missing, malformed or taken), drops empty
    /// and `-` source keys and an unknown origin, sorts and dedupes `from:` and `sessions:`, gives a
    /// sourceless note its origin by stamp (frontmatter for a file without it), writes a `check`
    /// line and reports what is left; a clean store says so, exit 0; a failed write is exit 1.
    #[test]
    fn check() -> Outcome {
        let root = temp("check")?;
        let notes = [
            (
                "memories/alpha/first.md",
                "---\nid: 0a0a0a0a0a0a\nname: First\norigin: routine\nsource: encode\n---\n\nbody\n",
            ),
            (
                "memories/alpha/noid.md",
                "---\nname: No id\nsource: remember 2026-11-01T00:00:00Z \u{b7} -\n---\n\nbody\n",
            ),
            (
                "memories/alpha/second.md",
                "---\nid: 0a0a0a0a0a0a\nname: Second\nsession: @b\n---\n\nbody\n",
            ),
            ("memories/alpha/MEMORY.md", "never read\n"),
            ("memories/beta/loose.md", "no frontmatter\n"),
            (
                "knowledge/topic/bad.md",
                "---\nid: XYZ\nname: Bad\norigin: manual\nfrom: 1b1b1b1b1b1b nope 0e0e0e0e0e0e 0e0e0e0e0e0e\nsource: consolidate\n---\n\nbody\n",
            ),
            (
                "traces/b/empty.md",
                "---\nid: 2b2b2b2b2b2b\nfrom:\norigin: -\nsessions:\nstrength: 3\nsource: dream 2026-01-01\n---\n\nbody\n",
            ),
            (
                "traces/b/odd.md",
                "---\nid: 3c3c3c3c3c3c\nsessions: @c @b notuuid @b\nsource: encode\n---\n\nbody\n",
            ),
        ];
        plant(&root, &notes)?;
        // rewrite lines: a merge ending 1b and 0d into 4d, which a later prune ends; 0d ended
        // again; a line of no rewrite's shape; odd's live id ended; a keep that ends 5f into 6a,
        // which nothing accounts for; a keep that continues empty's note; a graduation to an
        // artifact
        let rewrite = |second: u8, op: &str, from: &[&str], to: Value| {
            let entries: Vec<Value> = from
                .iter()
                .map(|id| json!({"digest": "d", "id": id, "path": "p", "sessions": []}))
                .collect();
            json!({"at": format!("2026-11-01T00:00:0{second}Z"), "from": entries, "kind": "rewrite", "machine": "studio", "model": null, "op": op, "reason": null, "to": to}).to_string()
        };
        let into = |id: &str| json!({"id": id, "path": "p"});
        plant(
            &root,
            &[(
                "ledger/2026/11/01.jsonl",
                &[
                    rewrite(
                        1,
                        "merge",
                        &["1b1b1b1b1b1b", "0d0d0d0d0d0d"],
                        into("4d4d4d4d4d4d"),
                    ),
                    rewrite(2, "prune", &["0d0d0d0d0d0d"], Value::Null),
                    r#"{"at":"2026-11-01T00:00:03Z","from":"x","kind":"rewrite","op":"forget"}"#
                        .to_owned(),
                    rewrite(4, "prune", &["3c3c3c3c3c3c"], Value::Null),
                    rewrite(5, "prune", &["4d4d4d4d4d4d"], Value::Null),
                    rewrite(6, "keep", &["5f5f5f5f5f5f"], into("6a6a6a6a6a6a")),
                    rewrite(7, "keep", &["2b2b2b2b2b2b"], into("2b2b2b2b2b2b")),
                    rewrite(
                        8,
                        "graduate",
                        &["7b7b7b7b7b7b"],
                        json!({"artifact": "AGENTS.md"}),
                    ),
                ]
                .join("\n"),
            )],
        )?;
        let envs = [("SANDMAN_ROOT", root.as_str())];
        let read = |path: &str| fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
        let all = || notes.map(|note| masked(&read(note.0))).concat();
        let before = all();
        let left = [
            "knowledge/topic/bad.md: 3: from: nope is not an id",
            "knowledge/topic/bad.md: 4: from 0e0e0e0e0e0e was never ended",
            "traces/b/empty.md: 3: strength is counted, never stored",
            "traces/b/odd.md: 3: sessions: notuuid is not a session id",
            "traces/b/odd.md: 4: id 3c3c3c3c3c3c was ended",
            "ledger 2026-11-01T00:00:02Z: 5: id 0d0d0d0d0d0d ended again",
            "ledger 2026-11-01T00:00:03Z: 5: not a rewrite line",
            "ledger 2026-11-01T00:00:06Z: 5: to 6a6a6a6a6a6a is neither active nor ended later",
        ];
        let bad = [
            "alpha/noid.md: 1: no id",
            "alpha/noid.md: 2: no source",
            "alpha/second.md: 1: id 0a0a0a0a0a0a is also alpha/first.md's",
            "beta/loose.md: 1: no id",
            "beta/loose.md: 2: no source",
            "knowledge/topic/bad.md: 1: id XYZ is not 12 lowercase hex",
            "knowledge/topic/bad.md: 2: origin manual is not hand, import or routine",
            left[0],
            "knowledge/topic/bad.md: 3: from is not sorted once",
            left[1],
            "traces/b/empty.md: 2: from is \"\"",
            "traces/b/empty.md: 2: origin is \"-\"",
            "traces/b/empty.md: 2: sessions is \"\"",
            "traces/b/empty.md: 2: no source",
            left[2],
            left[3],
            "traces/b/odd.md: 3: sessions is not sorted once",
            left[4],
            left[5],
            left[6],
            left[7],
        ];
        same(
            &format!(
                "{}{}{}",
                sandman(&envs, &["check"], "")?,
                fs::exists(format!("{root}/machine"))?,
                all() == before
            ),
            &format!("1\n{}\nfalsetrue", bad.join("\n")),
        )?;
        let fixed = sandman(
            &[&envs[..], &[("SANDMAN_MACHINE", "studio")]].concat(),
            &["check", "--fix"],
            "",
        )?;
        same(
            &format!(
                "{fixed}{}\n{}",
                all().replace('@', ID),
                ledger(&root)?
                    .lines()
                    .find(|line| line.contains(r#""kind":"check""#))
                    .unwrap_or_default()
            ),
            &format!(
                "1\ncheck: fixed 6\n{}\n{}\n{}",
                left.join("\n"),
                [
                    "---\nid: <id>\nname: First\norigin: routine\nsource: encode\n---\n\nbody\n",
                    "---\nid: <id>\nname: No id\norigin: hand\nsource: remember 2026-11-01T00:00:00Z \u{b7} -\n---\n\nbody\n",
                    "---\nid: <id>\nname: Second\nsession: @b\n---\n\nbody\n",
                    "never read\n",
                    "---\nid: <id>\norigin: import\n---\n\nno frontmatter\n",
                    "---\nid: <id>\nname: Bad\nfrom: 0e0e0e0e0e0e 1b1b1b1b1b1b nope\nsource: consolidate\n---\n\nbody\n",
                    "---\nid: <id>\nstrength: 3\norigin: routine\nsource: dream 2026-01-01\n---\n\nbody\n",
                    "---\nid: <id>\nsessions: @b @c notuuid\nsource: encode\n---\n\nbody\n",
                ]
                .concat()
                .replace('@', ID),
                r#"{"at":"A","fixed":6,"kind":"check","machine":"studio"}"#
            ),
        )?;
        // a valid id kept, each minted one new
        let ids: BTreeSet<String> = notes
            .iter()
            .filter(|note| !note.0.ends_with("MEMORY.md"))
            .map(|note| read(note.0).lines().nth(1).unwrap_or_default().to_owned())
            .collect();
        same(
            &format!(
                "{} {}",
                ids.len(),
                ["0a0a0a0a0a0a", "2b2b2b2b2b2b", "3c3c3c3c3c3c"]
                    .iter()
                    .all(|id| ids.contains(&format!("id: {id}")))
            ),
            "7 true",
        )?;
        for path in [
            "knowledge/topic/bad.md",
            "traces/b/empty.md",
            "traces/b/odd.md",
        ] {
            fs::remove_file(format!("{root}/{path}"))?;
        }
        fs::remove_dir_all(format!("{root}/ledger"))?;
        same(
            &sandman(&envs, &["check"], "")?,
            "0\ncheck: 4 notes, 0 held, 0 released: clean\n",
        )?;
        let blocked = format!("{root}/blocked");
        plant(&blocked, &[("memories/locked/x.md", "no id\n")])?;
        fs::set_permissions(
            format!("{blocked}/memories/locked"),
            Permissions::from_mode(0o555),
        )?;
        let failed = sandman(
            &[("SANDMAN_ROOT", blocked.as_str())],
            &["check", "--fix"],
            "",
        );
        fs::set_permissions(
            format!("{blocked}/memories/locked"),
            Permissions::from_mode(0o755),
        )?;
        same(
            &failed?,
            "1\nsandman check: Permission denied (os error 13)\n",
        )
    }

    /// Prospective memory against a fixed local today, Saturday 2026-11-14: `defer` resolves each
    /// time form to a date and keeps any other words as an event, a malformed date's too; a
    /// missing what or when is refused, a failed write is exit 1. `due` lists the due ones most
    /// overdue first, then those waiting on an event, `--all` the upcoming after them by date;
    /// `done`, `drop` and a push rewrite one in place, an unknown or ambiguous id refused; each a
    /// ledger line. The seed lists ten and counts the rest. Without the fixed day, `today` is the
    /// date in `$TZ`.
    #[test]
    fn defer() -> Outcome {
        let root = fs::canonicalize(temp("defer")?)?
            .to_str()
            .ok_or("root")?
            .to_owned();
        let (session, work, odd) = (
            format!("{ID}a"),
            format!("{root}/work"),
            format!("{root}/odd"),
        );
        fs::create_dir_all(&work)?;
        let envs = [
            ("HOME", root.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", &root),
            ("SANDMAN_TODAY", "2026-11-14"),
        ];
        let (mut ids, mut got) = (Vec::new(), String::new());
        for when in [
            "today",
            "Tomorrow",
            "saturday",
            "monday",
            "2026-12-01",
            "+3d",
            "+2w",
            "2026-11-02",
            " after grove ships ",
        ] {
            let what = format!("sample: {}", when.trim());
            let mut args = vec!["defer", &what, "--when", when, "--session", &session];
            if when == "monday" {
                args.extend(["--about", &work]);
            }
            let out = sandman(&envs, &args, "")?;
            let id = out.get(2..10).unwrap_or_default().to_owned();
            got.push_str(&out.replace(&id, "<id>"));
            ids.push(id);
        }
        same(
            &got,
            &[
                "2026-11-14",
                "2026-11-15",
                "2026-11-21",
                "2026-11-16",
                "2026-12-01",
                "2026-11-17",
                "2026-11-28",
                "2026-11-02",
                "waiting: after grove ships",
            ]
            .map(|shown| format!("0\n<id> {shown}\n"))
            .concat(),
        )?;
        let refused = "2\nsandman defer: takes \"<what>\" first, or --id <id>, and --when today|tomorrow|<weekday>|YYYY-MM-DD|+<n>d|+<n>w|someday|<event>\n";
        for args in [
            &["defer", "x"][..],
            &["defer", "x", "--when", " "],
            &["defer", "--when", "today"],
            &["defer", "--id", "x"],
        ] {
            same(&sandman(&envs, args, "")?, refused)?;
        }
        let row = |at: usize, when: &str, about: &str| {
            let what = [
                "today",
                "Tomorrow",
                "saturday",
                "monday",
                "2026-12-01",
                "+3d",
                "+2w",
                "2026-11-02",
                "after grove ships",
            ][at];
            let id = ids.get(at).map_or("", String::as_str);
            format!("  \u{b7} {id} {when} \u{2014} sample: {what}{about}\n")
        };
        let header = "due \u{b7} deferred work: raise it with the person, never start it unasked\n";
        let due = [
            row(7, "2026-11-02", ""),
            row(0, "2026-11-14", ""),
            row(8, "waiting: after grove ships", ""),
        ]
        .concat();
        same(&sandman(&envs, &["due"], "")?, &format!("0\n{header}{due}"))?;
        same(
            &sandman(&envs, &["due", "--all"], "")?,
            &format!(
                "0\n{header}{due}{}",
                [
                    row(1, "2026-11-15", ""),
                    row(3, "2026-11-16", " (~/work)"),
                    row(5, "2026-11-17", ""),
                    row(2, "2026-11-21", ""),
                    row(6, "2026-11-28", ""),
                    row(4, "2026-12-01", ""),
                ]
                .concat()
            ),
        )?;
        // closed by its whole id or a unique start; pushed to a new when, an event to a date
        plant(
            &root,
            &[
                ("intentions/abc00001.md", ""),
                ("intentions/abc00002.md", ""),
            ],
        )?;
        let id = |at: usize| ids.get(at).map_or("", String::as_str);
        let mut closes = String::new();
        for args in [
            &[
                "done",
                id(7),
                "--note",
                "sample: ran it",
                "--session",
                &session,
            ][..],
            &["drop", id(0).get(..7).unwrap_or_default()],
            &["defer", "--id", id(8), "--when", "+5d"],
            &["done", "zz"],
            &["drop", "abc"],
            &["done"],
        ] {
            closes.push_str(&sandman(&envs, args, "")?);
        }
        same(
            &closes,
            &format!(
                "0\n{} done\n0\n{} dropped\n0\n{} 2026-11-19\n1\nsandman done: zz is not one intention's id (0 match)\n1\nsandman drop: abc is not one intention's id (2 match)\n1\nsandman done:  is not one intention's id (0 match)\n",
                id(7),
                id(0),
                id(8)
            ),
        )?;
        same(&sandman(&envs, &["due"], "")?, "0\nnothing due\n")?;
        let mut files = String::new();
        for at in [7, 8, 3] {
            let whole = fs::read_to_string(format!("{root}/intentions/{}.md", id(at)))?;
            for line in whole.lines() {
                let stamped = ["created: ", "closed: "]
                    .iter()
                    .find(|key| line.starts_with(**key));
                files.push_str(
                    &stamped.map_or_else(|| line.to_owned(), |key| format!("{key}<now>")),
                );
                files.push('\n');
            }
        }
        same(
            &files,
            &format!(
                "---\ndue: 2026-11-02\ncreated: <now>\nsession: {session}\nstate: done\nclosed: <now>\nnote: sample: ran it\n---\n\nsample: 2026-11-02\n---\ndue: 2026-11-19\ncreated: <now>\nsession: {session}\nstate: open\n---\n\nsample: after grove ships\n---\ndue: 2026-11-16\ncreated: <now>\nabout: {work}\nsession: {session}\nstate: open\n---\n\nsample: monday\n"
            ),
        )?;
        let mut lines = ledger(&root)?;
        for (at, held) in ids.iter().enumerate() {
            lines = lines.replace(held.as_str(), &format!("<{at}>"));
        }
        let deferred = |at: usize, field: &str, when: &str| {
            let mut line = json!({"at": "A", "id": format!("<{at}>"), "kind": "defer", "machine": "studio", "session": session});
            line[field] = when.into();
            line.to_string()
        };
        same(
            &lines,
            &[
                deferred(0, "due", "2026-11-14"),
                deferred(1, "due", "2026-11-15"),
                deferred(2, "due", "2026-11-21"),
                deferred(3, "due", "2026-11-16"),
                deferred(4, "due", "2026-12-01"),
                deferred(5, "due", "2026-11-17"),
                deferred(6, "due", "2026-11-28"),
                deferred(7, "due", "2026-11-02"),
                deferred(8, "after", "after grove ships"),
                format!(r#"{{"at":"A","id":"<7>","kind":"done","machine":"studio","note":"sample: ran it","session":"{session}"}}"#),
                r#"{"at":"A","id":"<0>","kind":"drop","machine":"studio","session":null}"#.to_owned(),
                r#"{"at":"A","due":"2026-11-19","id":"<8>","kind":"push","machine":"studio","session":null}"#.to_owned(),
            ]
            .join("\n"),
        )?;
        // twelve due: the seed lists ten, then how many more
        let many = format!("{root}/many");
        for day in 1u8..=12 {
            plant(
                &many,
                &[(
                    &format!("intentions/{day:08}.md"),
                    &format!(
                        "---\ndue: 2026-11-{day:02}\ncreated: 2026-10-01T00:00:00Z\nstate: open\n---\n\nsample: {day}\n"
                    ),
                )],
            )?;
        }
        let seeded = sandman(
            &[
                ("SANDMAN_MACHINE", "studio"),
                ("SANDMAN_ROOT", &many),
                ("SANDMAN_TODAY", "2026-11-14"),
            ],
            &["recall"],
            &format!(r#"{{"session":"{session}","interactive":true}}"#),
        )?;
        let block = seeded
            .split_once("\n\n")
            .and_then(|(_, rest)| rest.split_once("always \u{b7}"))
            .map_or("", |(block, _)| block);
        same(
            block,
            &format!(
                "{header}{}  \u{2026} 2 more: sandman due\n",
                (1u8..=10)
                    .map(|day| format!(
                        "  \u{b7} {day:08} 2026-11-{day:02} \u{2014} sample: {day}\n"
                    ))
                    .collect::<Vec<_>>()
                    .concat()
            ),
        )?;
        // a malformed date is an event's words; a blocked store fails the write
        same(
            sandman(
                &[
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", &odd),
                    ("SANDMAN_TODAY", "2026-11-14"),
                ],
                &["defer", "x", "--when", "2026-02-30"],
                "",
            )?
            .get(11..)
            .unwrap_or_default(),
            "waiting: 2026-02-30\n",
        )?;
        plant(&root, &[("blocked/intentions", "")])?;
        let blocked = sandman(
            &[("SANDMAN_ROOT", &format!("{root}/blocked"))],
            &["defer", "x", "--when", "today"],
            "",
        )?;
        same(blocked.get(..17).unwrap_or_default(), "1\nsandman defer: ")?;
        // the local date: the zone's, each side of the date line
        for zone in ["Pacific/Kiritimati", "Etc/GMT+12"] {
            let local = Command::new("date").arg("+%F").env("TZ", zone).output()?;
            same(
                sandman(
                    &[
                        ("SANDMAN_MACHINE", "studio"),
                        ("SANDMAN_ROOT", &odd),
                        ("TZ", zone),
                    ],
                    &["defer", "x", "--when", "today"],
                    "",
                )?
                .get(11..)
                .unwrap_or_default(),
                &String::from_utf8(local.stdout)?,
            )?;
        }
        Ok(())
    }

    /// `--when someday` parks an intention: a new one with no date or event, a pushed one keeping
    /// its own. `due` and the seed hide the parked; `--all` lists them last, by date then created;
    /// any other when unparks one, and a close keeps the mark.
    #[test]
    fn someday() -> Outcome {
        let root = temp("someday")?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
            ("SANDMAN_TODAY", "2026-11-14"),
        ];
        plant(
            &root,
            &[
                (
                    "intentions/0000000a.md",
                    "---\nafter: after grove ships\ncreated: 2026-10-01T00:00:00Z\nstate: open\n---\n\nsample: event\n",
                ),
                (
                    "intentions/0000000b.md",
                    "---\ndue: 2026-11-02\ncreated: 2026-10-01T00:00:00Z\nstate: open\n---\n\nsample: dated\n",
                ),
            ],
        )?;
        let mut got = String::new();
        for args in [
            &["defer", "--id", "0000000a", "--when", " Someday "][..],
            &["defer", "--id", "0000000b", "--when", "someday"],
            &["defer", "sample: new", "--when", "someday"],
        ] {
            got.push_str(&sandman(&envs, args, "")?);
        }
        let fresh = fs::read_dir(format!("{root}/intentions"))?
            .filter_map(|entry| entry.ok()?.path().file_stem()?.to_str().map(str::to_owned))
            .find(|stem| !stem.starts_with("0000000"))
            .ok_or("fresh")?;
        same(
            &got.replace(&fresh, "<id>"),
            "0\n0000000a someday\n0\n0000000b someday\n0\n<id> someday\n",
        )?;
        same(&sandman(&envs, &["due"], "")?, "0\nnothing due\n")?;
        let seed = sandman(
            &envs,
            &["recall"],
            &format!(r#"{{"session":"{ID}a","interactive":true}}"#),
        )?;
        same(&seed.contains("due \u{b7}").to_string(), "false")?;
        let header = "due \u{b7} deferred work: raise it with the person, never start it unasked\n";
        same(
            &sandman(&envs, &["due", "--all"], "")?.replace(&fresh, "<id>"),
            &format!(
                "0\n{header}  \u{b7} 0000000a someday: waiting: after grove ships \u{2014} sample: event\n  \u{b7} <id> someday \u{2014} sample: new\n  \u{b7} 0000000b someday: 2026-11-02 \u{2014} sample: dated\n"
            ),
        )?;
        same(
            &fs::read_to_string(format!("{root}/intentions/0000000a.md"))?,
            "---\nafter: after grove ships\nsomeday: 2026-11-14\ncreated: 2026-10-01T00:00:00Z\nstate: open\n---\n\nsample: event\n",
        )?;
        // any other when unparks; a close keeps the mark
        let mut unparked = String::new();
        for args in [
            &["defer", "--id", "0000000a", "--when", "after grove ships"][..],
            &["defer", "--id", "0000000b", "--when", "2026-11-02"],
            &["done", &fresh],
        ] {
            unparked.push_str(&sandman(&envs, args, "")?);
        }
        same(
            &unparked.replace(&fresh, "<id>"),
            "0\n0000000a waiting: after grove ships\n0\n0000000b 2026-11-02\n0\n<id> done\n",
        )?;
        same(
            &sandman(&envs, &["due"], "")?,
            &format!(
                "0\n{header}  \u{b7} 0000000b 2026-11-02 \u{2014} sample: dated\n  \u{b7} 0000000a waiting: after grove ships \u{2014} sample: event\n"
            ),
        )?;
        same(
            &fs::read_to_string(format!("{root}/intentions/{fresh}.md"))?
                .lines()
                .filter(|line| line.starts_with("someday") || line.starts_with("state"))
                .collect::<Vec<_>>()
                .join("\n"),
            "someday: 2026-11-14\nstate: done",
        )?;
        let lines = ledger(&root)?;
        same(
            &lines.lines().take(2).collect::<Vec<_>>().join("\n"),
            r#"{"at":"A","id":"0000000a","kind":"push","machine":"studio","session":null,"someday":"2026-11-14"}
{"at":"A","id":"0000000b","kind":"push","machine":"studio","session":null,"someday":"2026-11-14"}"#,
        )
    }

    /// The tick encodes this machine's taken episodes one a tick, oldest first, through the stub
    /// encoder: the guidance override, the contract and the digest on its stdin (highlights first,
    /// results dropped, the middle cut) and both guard variables in its env; traces into the bank
    /// of the directory they are about, else the cwd's, a clash `_2`; zero traces; skipped without
    /// a run, gone, and failed four ways with no files. A stop mid-run kills the
    /// encoder's group and writes no line, so the next daemon runs it again, into its timeout.
    #[test]
    fn encode() -> Outcome {
        let root = temp("encode")?;
        let (stub, work) = (format!("{root}/stub.sh"), format!("{root}/work"));
        let trace = r#"{"type":"feedback","name":"Sample: pass the clock in!","description":"sample: one line","body":"sample: the body\n\nWhy: sample."}"#;
        let about = |dir: &str| trace.replacen('{', &format!(r#"{{"about":"{work}/{dir}","#), 1);
        let (elsewhere, missing) = (about("elsewhere"), about("missing"));
        let filler = "x".repeat(3000);
        let ran = |name: &str, input: &str| json!({"type": "tool_use", "name": name, "input": {"command": input, "file_path": input}});
        let user = |cwd: &str, text: &str| json!({"type": "user", "cwd": cwd, "message": {"content": text}});
        let transcript = [
            user(&format!("{work}/r/gone"), "case two"),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "sample: on it"}, ran("Bash", "sandman remember \"sample: keep the clock\""), ran("Bash", "sandman remember \"sample: not yet saved\"")]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "sample: dropped"}]}}),
            json!({"type": "user", "message": {"content": [{"type": "text", "text": filler}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "name": "Read", "input": {"file_path": "/work/sample.rs"}}, {"type": "text", "text": "sample: done"}]}}),
        ]
        .map(|line| line.to_string())
        .join("\n");
        let mut files = vec![
            ("archive/a.jsonl".to_owned(), transcript),
            (
                "stub.sh".to_owned(),
                format!(
                    r#"echo "env $CLAUDE_MEMORY_PIPELINE $SANDMAN_NO_TAKE" >> "$0.log"
T='{trace}'
case $(tee -a "$0.log" | sed -n 's/^user: case //p') in
  two) printf '```json\n{{"traces":[%s,%s]}}\n```\n' "$T" "$T";;
  one) printf '{{"traces":[%s]}}\n' "$T";;
  none) printf '{{"traces":[]}}\n';;
  exit) printf 'sample: broke\n' >&2; exit 3;;
  junk) printf 'not json\n';;
  type) printf '{{"traces":[{{"type":"opinion","name":"x","description":"x","body":"x"}}]}}\n';;
  about) printf '{{"traces":[%s]}}\n' '{elsewhere}';;
  nodir) printf '{{"traces":[%s]}}\n' '{missing}';;
  slow) echo $$ >> "$0.pid"; exec sleep 30;;
esac
"#
                ),
            ),
            (
                "work/r/main/.git".to_owned(),
                "gitdir: /sample/bare/worktrees/main\n".to_owned(),
            ),
            (
                "work/r/next/.git".to_owned(),
                "gitdir: /sample/bare/worktrees/next\n".to_owned(),
            ),
            ("work/repo/.git/worktrees/x/HEAD".to_owned(), String::new()),
            (
                "work/repo/.claude/worktrees/x/.git".to_owned(),
                format!("gitdir: {work}/repo/.git/worktrees/x\n"),
            ),
            ("work/repo/src/lib.rs".to_owned(), String::new()),
            ("work/elsewhere/README".to_owned(), String::new()),
            // what session a remembered on the fly; a dream of it is not
            (
                "memories/-sample/user_said.md".to_owned(),
                "---\nname: Sample: said once\ndescription: sample: a memory remembered\ntype: user\nsession: @a\nsource: remember 2026-11-09T08:00:10Z \u{b7} @a\n---\n\nsample: other\n".to_owned(),
            ),
            (
                "memories/-sample/user_dreamed.md".to_owned(),
                "---\nname: Sample: dreamed\ndescription: x\ntype: user\nsession: @a\nsource: dream\n---\n\nsample: keep the clock\n".to_owned(),
            ),
            (
                "traces/-sample/feedback_kept.md".to_owned(),
                "---\nname: Sample: keep the clock\ndescription: sample: remembered at once\ntype: feedback\ncreated: 2999-01-01T00:00:00Z\nsession: @a\nsource: remember 2026-11-09T08:00:20Z \u{b7} @a\n---\n\nsample:  keep\n the clock\n".to_owned(),
            ),
            (
                "prompts/encode.md".to_owned(),
                "sample: guidance\n".to_owned(),
            ),
        ];
        let mut ledger = Vec::new();
        // the episodes, oldest first: (letter, its case, its cwd, its start's interactive, its machine)
        for (minute, (letter, case, cwd, interactive, machine)) in [
            ("a", "", "", true, "studio"),
            ("b", "one", "/repo/.claude/worktrees/x", true, "studio"),
            ("c", "one", "/repo/src", true, "studio"),
            ("d", "one", "", true, "studio"),
            ("e", "none", "/repo", true, "studio"),
            ("f", "one", "/repo", false, "studio"),
            ("g", "", "", true, "studio"),
            ("h", "exit", "/repo", true, "studio"),
            ("i", "junk", "/repo", true, "studio"),
            ("j", "type", "/repo", true, "studio"),
            ("k", "one", "/repo", true, "laptop"),
            ("m", "about", "/repo", true, "studio"),
            ("n", "nodir", "/repo", true, "studio"),
            ("l", "slow", "/repo", true, "studio"),
        ]
        .into_iter()
        .enumerate()
        {
            if !case.is_empty() {
                let at = if cwd.is_empty() {
                    String::new()
                } else {
                    format!("{work}{cwd}")
                };
                files.push((
                    format!("archive/{letter}.jsonl"),
                    user(&at, &format!("case {case}")).to_string(),
                ));
            }
            ledger.push(format!(
                r#"{{"at":"2026-11-09T08:{minute:02}:00Z","interactive":{interactive},"kind":"start","machine":"{machine}","session":"{ID}{letter}"}}
{{"archived":"{root}/archive/{letter}.jsonl","at":"2026-11-09T08:{minute:02}:30Z","cwd":null,"kind":"end","machine":"{machine}","outcome":"taken","session":"{ID}{letter}"}}"#
            ));
        }
        // read after its take, e still encodes, once
        ledger.push(format!(
            r#"{{"at":"2026-11-09T09:00:00Z","file":"x","kind":"show","machine":"studio","session":"{ID}e"}}"#
        ));
        files.push(("ledger/2026/11/09.jsonl".to_owned(), ledger.join("\n")));
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let (home, encoder) = (
            format!("{root}/home"),
            format!("sh {stub} --model sample-model"),
        );
        let envs = [
            ("HOME", home.as_str()),
            ("SANDMAN_DIGEST_BYTES", "2000"),
            ("SANDMAN_ENCODER", encoder.as_str()),
            ("SANDMAN_TICK_MS", "10"),
        ];
        let (mut daemon, _) = serve(
            &root,
            &[&envs[..], &[("SANDMAN_ENCODE_MS", "60000")]].concat(),
        )?;
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        until(|| !read(&format!("{stub}.pid")).is_empty())?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let log = format!("{root}/run/serve.log");
        let (stopped, day) = (read(&log), date(&["+%Y/%m/%d"])?);
        let today = format!("{root}/ledger/{day}.jsonl");
        same(
            &format!(
                "{} {}",
                read(&today).contains(&format!("{ID}l")),
                stopped
                    .lines()
                    .last()
                    .and_then(|line| line.get(28..))
                    .unwrap_or_default()
            ),
            r#"false ,"event":"exit","reason":"signal TERM"}"#,
        )?;
        let (mut again, _) = serve(
            &root,
            &[&envs[..], &[("SANDMAN_ENCODE_MS", "300")]].concat(),
        )?;
        until(|| read(&today).contains(&format!("{ID}l")))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &again.0.id().to_string())?,
                again.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        // each encoded line's ids, the traces it wrote, counted here and matched to the files below
        let mut minted = BTreeSet::new();
        let lines = read(&today)
            .lines()
            .map(|line| {
                let mut entry: Value = serde_json::from_str(line)?;
                entry["at"] = json!(entry["at"].as_str().map(str::len));
                if let Some(ids) = entry["ids"].as_array() {
                    minted.extend(ids.iter().filter_map(Value::as_str).map(str::to_owned));
                    entry["ids"] = ids.len().into();
                }
                Ok(entry.to_string())
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        let line = |letter: &str, outcome: &str, traces: u8, error: &str| {
            let ids = if outcome == "encoded" {
                format!(r#""ids":{traces},"#)
            } else {
                String::new()
            };
            format!(
                r#"{{"at":20,{error}{ids}"kind":"encode","machine":"studio","outcome":"{outcome}","session":"{ID}{letter}","traces":{traces}}}"#
            )
        };
        same(
            &lines.join("\n"),
            &[
                line("a", "encoded", 2, ""),
                line("b", "encoded", 1, ""),
                line("c", "encoded", 1, ""),
                line("d", "encoded", 1, ""),
                line("e", "encoded", 0, ""),
                line("f", "skipped", 0, ""),
                line("g", "gone", 0, ""),
                line("h", "failed", 0, r#""error":"exit status: 3: sample: broke","#),
                line("i", "failed", 0, r#""error":"output: EOF while parsing a value at line 1 column 1","#),
                line(
                    "j",
                    "failed",
                    0,
                    r#""error":"output: not a trace: {\"body\":\"x\",\"description\":\"x\",\"name\":\"x\",\"type\":\"opinion\"}","#,
                ),
                line("m", "encoded", 1, ""),
                line("n", "encoded", 1, ""),
                line("l", "failed", 0, r#""error":"timed out after 300 ms","#),
            ]
            .join("\n"),
        )?;
        // what the stub read, run by run: the first whole, the rest by their case
        let seen = read(&format!("{stub}.log"));
        let runs: Vec<&str> = seen.split("env 1 1\n").skip(1).collect();
        let cases: Vec<&str> = runs
            .iter()
            .map(|run| {
                run.lines()
                    .find_map(|said| said.strip_prefix("user: case "))
                    .unwrap_or_default()
            })
            .collect();
        same(
            &format!("{}\n{cases:?}", runs.first().unwrap_or(&"")),
            &format!(
                "sample: guidance\n\n{}\n# episode\ndate: 2026-11-09T08:00:30Z\ncwd: {work}/r/gone\n\n# already remembered\n- Sample: said once \u{2014} sample: a memory remembered\n- Sample: keep the clock \u{2014} sample: remembered at once\n\n# highlights\n- sample: not yet saved\n\n# transcript\nuser: case two\nassistant: sample: on it\ntool: Bash sandman remember \"sample: keep the clock\"\ntool: Bash sandman remember \"sample: not yet saved\"\n\u{2026} 3007 bytes omitted \u{2026}\ntool: Read /work/sample.rs\nassistant: sample: done\n\n{:?}",
                include_str!("../src/prompts/encode.contract.md"),
                [
                    "two", "one", "one", "one", "none", "exit", "junk", "type", "about", "nodir",
                    "slow", "slow"
                ]
            ),
        )?;
        // every encoder the stop and the timeout ended is gone, its group with it
        for pid in read(&format!("{stub}.pid")).lines() {
            same(&kill("-0", pid)?.to_string(), "false")?;
        }
        let key = |dir: &str| dir.replace(|letter: char| !letter.is_ascii_alphanumeric(), "-");
        let mut written = Vec::new();
        for bank in fs::read_dir(format!("{root}/traces"))? {
            for file in fs::read_dir(bank?.path())? {
                let path = file?.path();
                written.push(
                    path.strip_prefix(format!("{root}/traces"))?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        written.sort();
        let held: BTreeSet<String> = written
            .iter()
            .filter_map(|file| {
                read(&format!("{root}/traces/{file}"))
                    .lines()
                    .nth(1)
                    .and_then(|said| said.strip_prefix("id: "))
                    .map(str::to_owned)
            })
            .collect();
        same(&format!("{} {}", minted.len(), held == minted), "7 true")?;
        let first = read(&format!(
            "{root}/traces/{}/feedback_sample_pass_the_clock_in.md",
            key(&format!("{work}/r"))
        ));
        let now = first
            .lines()
            .nth(5)
            .and_then(|said| said.strip_prefix("created: "))
            .unwrap_or_default();
        let mut want = [
            format!(
                "{}/feedback_sample_pass_the_clock_in.md",
                key(&format!("{work}/r"))
            ),
            format!(
                "{}/feedback_sample_pass_the_clock_in_2.md",
                key(&format!("{work}/r"))
            ),
            format!(
                "{}/feedback_sample_pass_the_clock_in.md",
                key(&format!("{work}/repo"))
            ),
            format!(
                "{}/feedback_sample_pass_the_clock_in.md",
                key(&format!("{work}/repo/src"))
            ),
            format!("{}/feedback_sample_pass_the_clock_in.md", key(&home)),
            "-sample/feedback_kept.md".to_owned(),
            format!(
                "{}/feedback_sample_pass_the_clock_in.md",
                key(&format!("{work}/elsewhere"))
            ),
            format!(
                "{}/feedback_sample_pass_the_clock_in_2.md",
                key(&format!("{work}/repo"))
            ),
        ];
        want.sort();
        let abouts = [("elsewhere", ""), ("repo", "_2")].map(|(dir, clash)| {
            read(&format!(
                "{root}/traces/{}/feedback_sample_pass_the_clock_in{clash}.md",
                key(&format!("{work}/{dir}"))
            ))
            .lines()
            .nth(6)
            .unwrap_or_default()
            .to_owned()
        });
        same(
            &format!(
                "{}{written:?}\n{abouts:?}",
                masked(&first.replace(now, "<now>"))
            ),
            &format!(
                "---\nid: <id>\nname: Sample: pass the clock in!\ndescription: sample: one line\ntype: feedback\ncreated: <now>\nsession: {ID}a\narchived: {root}/archive/a.jsonl\nsource: encode <now> \u{b7} {ID}a \u{b7} model=sample-model\n---\n\nsample: the body\n\nWhy: sample.\n{want:?}\n{:?}",
                [
                    format!("about: {work}/elsewhere"),
                    format!("about: {work}/missing")
                ]
            ),
        )
    }

    /// Encode's digest lists under `# recalled` each note the session's recall lines sent (by
    /// path, else id) and no verdict of the session judged, shown or not; its reply's verdicts on
    /// them are rethink lines by `encode`, a judged send an example. A verdict on an unlisted note,
    /// two on one, or `verdicts` not a list fails the episode, nothing written.
    #[test]
    fn verdicts() -> Outcome {
        let root = temp("verdicts")?;
        let stub = format!("{root}/stub.sh");
        let note = |name: &str| {
            format!(
                "---\nname: {name}\ndescription: sample: {name}\ntype: feedback\n---\n\nsample\n"
            )
        };
        let (used, idle, judged) = (note("used"), note("idle"), note("judged"));
        let mut files = vec![
            ("memories/-sample/feedback_used.md".to_owned(), used),
            ("memories/-sample/feedback_idle.md".to_owned(), idle.replace("---\nname", "---\nid: 0123456789ab\nname")),
            ("memories/-sample/feedback_judged.md".to_owned(), judged),
            (
                "stub.sh".to_owned(),
                r#"V='{"file":"-sample/feedback_used.md","verdict":"used","why":"sample: acted on"}'
case $(tee -a "$0.log" | sed -n 's/^user: case //p') in
  judge) printf '{"traces":[],"verdicts":[%s,{"file":"-sample/feedback_idle.md","verdict":"irrelevant"}]}\n' "$V";;
  unlisted) printf '{"traces":[],"verdicts":[{"file":"-sample/feedback_judged.md","verdict":"wrong"}]}\n';;
  twice) printf '{"traces":[],"verdicts":[%s,%s]}\n' "$V" "$V";;
  shape) printf '{"traces":[],"verdicts":"sample"}\n';;
esac
"#
                .to_owned(),
            ),
        ];
        let mut ledger = vec![
            // p sent all three, read one, judged one in session; the idle one by its id, under an
            // older path; a gone note is no candidate
            r#"{"at":"2026-11-09T07:00:00Z","cue":"sample: first","kind":"recall","sent":[{"file":"-sample/feedback_used.md","id":null},{"file":"-sample/feedback_old.md","id":"0123456789ab"},{"file":"-sample/feedback_gone.md","id":null}],"session":"@p"}"#.to_owned(),
            r#"{"at":"2026-11-09T07:01:00Z","cue":"sample: second","kind":"recall","sent":[{"file":"-sample/feedback_judged.md","id":null}],"session":"@p"}"#.to_owned(),
            r#"{"at":"2026-11-09T07:02:00Z","file":"-sample/feedback_used.md","kind":"show","session":"@p"}"#.to_owned(),
            r#"{"at":"2026-11-09T07:03:00Z","by":"agent","file":"-sample/feedback_judged.md","id":null,"kind":"rethink","session":"@p"}"#.to_owned(),
            r#"{"at":"2026-11-09T07:04:00Z","cue":"sample: third","kind":"recall","sent":[{"file":"-sample/feedback_used.md","id":null}],"session":"@q"}"#.to_owned(),
            r#"{"at":"2026-11-09T07:05:00Z","cue":"sample: third","kind":"recall","sent":[{"file":"-sample/feedback_used.md","id":null}],"session":"@r"}"#.to_owned(),
        ];
        for (minute, (letter, case)) in [
            ("p", "judge"),
            ("q", "unlisted"),
            ("r", "twice"),
            ("s", "shape"),
        ]
        .into_iter()
        .enumerate()
        {
            files.push((
                format!("archive/{letter}.jsonl"),
                json!({"type": "user", "message": {"content": format!("case {case}")}}).to_string(),
            ));
            ledger.push(format!(
                r#"{{"at":"2026-11-09T08:{minute:02}:00Z","interactive":true,"kind":"start","machine":"studio","session":"@{letter}"}}
{{"archived":"{root}/archive/{letter}.jsonl","at":"2026-11-09T08:{minute:02}:30Z","cwd":null,"kind":"end","machine":"studio","outcome":"taken","session":"@{letter}"}}"#
            ));
        }
        files.push(("ledger/2026/11/09.jsonl".to_owned(), ledger.join("\n")));
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let encoder = format!("sh {stub}");
        let (mut daemon, _) = serve(
            &root,
            &[
                ("SANDMAN_ENCODER", encoder.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        until(|| read(&today).matches(r#""kind":"encode""#).count() == 4)?;
        // SIGTERM, so the daemon's coverage counts
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let seen = read(&format!("{stub}.log"));
        let mut got: Vec<String> = seen
            .split_once("date: 2026-11-09T08:00:30Z")
            .and_then(|(_, rest)| rest.split_once("# transcript"))
            .map(|(digest, _)| vec![digest.to_owned()])
            .unwrap_or_default();
        for path in [today, format!("{root}/eval/recall.jsonl")] {
            for line in read(&path).lines() {
                let mut entry: Value = serde_json::from_str(line)?;
                entry["at"] = "A".into();
                entry["digest"] = json!(entry["digest"].as_str().map(str::len));
                got.push(entry.to_string());
            }
        }
        same(
            &got.join("\n").replace(ID, "@"),
            &[
                "\ncwd: unknown\n\n# recalled\n- -sample/feedback_idle.md \u{b7} idle \u{2014} sample: idle \u{b7} not shown\n- -sample/feedback_used.md \u{b7} used \u{2014} sample: used \u{b7} shown\n\n",
                r#"{"at":"A","by":"encode","cue":"sample: first","digest":null,"file":"-sample/feedback_used.md","id":null,"kind":"rethink","machine":"studio","session":"@p","verdict":"used","why":"sample: acted on"}"#,
                r#"{"at":"A","by":"encode","cue":"sample: first","digest":null,"file":"-sample/feedback_idle.md","id":"0123456789ab","kind":"rethink","machine":"studio","session":"@p","verdict":"irrelevant","why":null}"#,
                r#"{"at":"A","digest":null,"ids":[],"kind":"encode","machine":"studio","outcome":"encoded","session":"@p","traces":0}"#,
                r#"{"at":"A","digest":null,"error":"output: not a verdict: {\"file\":\"-sample/feedback_judged.md\",\"verdict\":\"wrong\"}","kind":"encode","machine":"studio","outcome":"failed","session":"@q","traces":0}"#,
                r#"{"at":"A","digest":null,"error":"output: not a verdict: {\"file\":\"-sample/feedback_used.md\",\"verdict\":\"used\",\"why\":\"sample: acted on\"}","kind":"encode","machine":"studio","outcome":"failed","session":"@r","traces":0}"#,
                r#"{"at":"A","digest":null,"error":"output: not a verdict: \"sample\"","kind":"encode","machine":"studio","outcome":"failed","session":"@s","traces":0}"#,
                r#"{"about":null,"at":"A","cue":"sample: first","digest":64,"id":null,"label":1,"path":"-sample/feedback_used.md","session":"@p","verdict":"used"}"#,
                r#"{"about":null,"at":"A","cue":"sample: first","digest":64,"id":"0123456789ab","label":0,"path":"-sample/feedback_idle.md","session":"@p","verdict":"irrelevant"}"#,
            ]
            .join("\n"),
        )
    }

    /// The model run reads its token file at each run, so the stub encoder rearranges it for the
    /// next: absent, nothing set and nothing noted; mode 600, its trimmed text in
    /// `$CLAUDE_CODE_OAUTH_TOKEN` and the file named on the line; mode 644, refused and the token
    /// unset; empty, ignored. The token reaches no log, ledger or run file.
    #[test]
    fn token() -> Outcome {
        let root = temp("token")?;
        let (stub, file) = (format!("{root}/stub.sh"), format!("{root}/token"));
        let mut files = vec![(
            "stub.sh".to_owned(),
            format!(
                r#"case=$(sed -n 's/^user: case //p')
echo "$case ${{CLAUDE_CODE_OAUTH_TOKEN-unset}}" >> "$0.log"
case $case in
  absent) printf ' sample-token \n' > {file}; chmod 600 {file};;
  secret) chmod 644 {file};;
  loose) : > {file}; chmod 600 {file};;
esac
printf '{{"traces":[]}}\n'
"#
            ),
        )];
        let mut ledger = Vec::new();
        for (minute, (letter, case)) in [
            ("a", "absent"),
            ("b", "secret"),
            ("c", "loose"),
            ("d", "empty"),
        ]
        .into_iter()
        .enumerate()
        {
            files.push((
                format!("archive/{letter}.jsonl"),
                json!({"type": "user", "message": {"content": format!("case {case}")}}).to_string(),
            ));
            ledger.push(format!(
                r#"{{"at":"2026-11-09T08:{minute:02}:00Z","interactive":true,"kind":"start","machine":"studio","session":"{ID}{letter}"}}
{{"archived":"{root}/archive/{letter}.jsonl","at":"2026-11-09T08:{minute:02}:30Z","cwd":null,"kind":"end","machine":"studio","outcome":"taken","session":"{ID}{letter}"}}"#
            ));
        }
        files.push(("ledger/2026/11/09.jsonl".to_owned(), ledger.join("\n")));
        plant(
            &root,
            &files
                .iter()
                .map(|planted| (planted.0.as_str(), planted.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let (home, encoder) = (format!("{root}/home"), format!("sh {stub}"));
        let (mut daemon, _) = serve(
            &root,
            &[
                ("HOME", home.as_str()),
                ("SANDMAN_CLAUDE_TOKEN_FILE", file.as_str()),
                ("SANDMAN_ENCODER", encoder.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        until(|| read(&today).contains(&format!("{ID}d")))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let lines: Vec<String> = read(&today)
            .lines()
            .map(|line| line.get(29..).unwrap_or_default().to_owned())
            .collect();
        let line = |letter: &str, token: &str| {
            format!(
                r#""ids":[],"kind":"encode","machine":"studio","outcome":"encoded","session":"{ID}{letter}",{token}"traces":0}}"#
            )
        };
        same(
            &format!("{}\n{}", lines.join("\n"), read(&format!("{stub}.log"))),
            &format!(
                "{}\nabsent unset\nsecret sample-token\nloose unset\nempty unset\n",
                [
                    line("a", ""),
                    line("b", &format!(r#""token":"{file}","#)),
                    line(
                        "c",
                        &format!(r#""token":"refused: {file}: mode 100644, want a regular file of mode 600","#)
                    ),
                    line("d", &format!(r#""token":"ignored: {file} is empty","#)),
                ]
                .join("\n")
            ),
        )?;
        let written = [
            "run/encode.err",
            "run/encode.in",
            "run/encode.out",
            "run/serve.log",
        ]
        .map(|path| read(&format!("{root}/{path}")))
        .concat();
        same(
            &format!("{written}{}", read(&today))
                .contains("sample-token")
                .to_string(),
            "false",
        )
    }

    /// The tick consolidates one quiet bank a tick, the one whose oldest trace is oldest, never
    /// while an episode waits: the stub consolidator reads the default guidance, the contract and
    /// the bank (whole memories within the budget, the rest listed) with both guard variables set;
    /// keep, merge and both prunes land, every consumed or pruned file and the reply moved under
    /// `.pruned/`; each malformed reply, and a write that fails, leaves the tree as it was and
    /// writes `failed`, which only a newer trace re-arms; a stop mid-run kills the consolidator and
    /// writes no line, so the next daemon runs it again, into its timeout; `chart` reads the stamp.
    #[test]
    fn consolidate() -> Outcome {
        let root = temp("consolidate")?;
        let stub = format!("{root}/stub.sh");
        let note = |name: &str, kind: &str, created: &str, rest: &str, body: &str| {
            format!(
                "---\nname: {name}\ndescription: sample: {name}\ntype: {kind}\ncreated: {created}\n{rest}---\n\n{body}\n"
            )
        };
        let trace = |name: &str, created: &str, letter: &str| {
            note(
                name,
                "feedback",
                created,
                &format!(
                    "session: @{letter}\narchived: /sample/{letter}.jsonl\nsource: encode {created} \u{b7} @{letter} \u{b7} model=opus\n"
                ),
                "sample: trace body",
            )
        };
        let (big, small) = ("x".repeat(700), "sample: memory body");
        let alpha = [
            (
                "traces/alpha/feedback_t_keep.md",
                // remembered on the fly: kept like any trace, its id, from, session and about
                // carried
                note(
                    "T keep",
                    "feedback",
                    "2026-11-01T01:00:00Z",
                    "about: /work/alpha\nsession: @a\nid: 0a0a0a0a0a0a\nfrom: 1b1b1b1b1b1b\nsource: remember 2026-11-01T01:00:00Z \u{b7} @a\n",
                    "sample: trace body",
                ),
            ),
            (
                "traces/alpha/feedback_t_merge.md",
                trace("T merge", "2026-11-01T01:01:00Z", "b"),
            ),
            (
                "traces/alpha/feedback_t_prune.md",
                trace("T prune", "2026-11-01T01:02:00Z", "c"),
            ),
            (
                "memories/alpha/project_m_merge.md",
                note(
                    "M merge",
                    "project",
                    "2026-10-01T00:00:00Z",
                    // provenance off its first stamp, moved to before the new one; its id first,
                    // its origin gone once it has sessions
                    "origin: import\nsessions: @c\nrecall: pin\nid: 2c2c2c2c2c2c\nsource: remember 2026-10-01T00:00:00Z\n",
                    "sample: before",
                ),
            ),
            (
                "memories/alpha/reference_m_prune.md",
                note("M prune", "reference", "2026-10-02T00:00:00Z", "", small),
            ),
            (
                "memories/alpha/user_m_listed.md",
                note("M listed", "user", "2026-10-03T00:00:00Z", "", &big),
            ),
        ];
        let mut files: Vec<(String, String)> = alpha
            .iter()
            .map(|file| (file.0.to_owned(), file.1.clone()))
            .collect();
        // the failing banks, oldest trace first; each stub case is its bank's name
        let failing = [
            "exit", "junk", "shape", "verb", "field", "ghost", "twice", "listed", "again",
            "unnamed", "locked", "rearm", "slow",
        ];
        for (minute, bank) in failing.iter().enumerate() {
            files.push((
                format!("traces/{bank}/feedback_t.md"),
                trace("T", &format!("2026-11-01T02:{minute:02}:00Z"), "d"),
            ));
        }
        for (path, body) in [
            ("again/project_m.md", small),
            ("listed/project_m.md", &big),
            ("locked/project_m.md", small),
        ] {
            files.push((
                format!("memories/{path}"),
                note("M", "project", "2026-10-04T00:00:00Z", "", body),
            ));
        }
        // the oldest trace of all, but its bank is not quiet: its newest is still to come
        for (file, created) in [
            ("old", "2026-11-01T00:00:00Z"),
            ("new", "2999-01-01T00:00:00Z"),
        ] {
            files.push((
                format!("traces/quiet/feedback_{file}.md"),
                trace("T", created, "e"),
            ));
        }
        let keep = r#"{"op":"keep","trace":"feedback_t_keep.md","type":"project","name":"Sample: kept","description":"sample: kept","body":"sample: kept body"}"#;
        let merge = r#"{"op":"merge","trace":"feedback_t_merge.md","memory":"project_m_merge.md","description":"sample: merged","body":"sample: merged body"}"#;
        let prunes = r#"{"op":"prune","trace":"feedback_t_prune.md","reason":"sample: says what project_m_merge.md says"},{"op":"prune","memory":"reference_m_prune.md","reason":"sample: superseded"}"#;
        files.push((
            "stub.sh".to_owned(),
            format!(
                r#"echo "env $CLAUDE_MEMORY_PIPELINE $SANDMAN_NO_TAKE" >> "$0.log"
case $(tee -a "$0.log" | sed -n '/^# bank$/{{n;p;}}' | tail -n 1) in
  alpha) printf '%s' '{{"ops":[{keep},{merge},{prunes}]}}';;
  exit) printf 'sample: broke\n' >&2; exit 3;;
  junk) printf 'not json\n';;
  shape) printf '{{"ops":{{}}}}';;
  verb) printf '{{"ops":[{{"op":"forget","trace":"feedback_t.md"}}]}}';;
  field) printf '{{"ops":[{{"op":"keep","trace":"feedback_t.md","type":"opinion","name":"x","description":"x","body":"x"}}]}}';;
  ghost) printf '{{"ops":[{{"op":"prune","trace":"feedback_nope.md","reason":"x"}}]}}';;
  twice) printf '{{"ops":[{{"op":"prune","trace":"feedback_t.md","reason":"x"}},{{"op":"prune","trace":"feedback_t.md","reason":"x"}}]}}';;
  listed) printf '{{"ops":[{{"op":"merge","trace":"feedback_t.md","memory":"project_m.md","description":"x","body":"x"}}]}}';;
  again) printf '{{"ops":[{{"op":"merge","trace":"feedback_t.md","memory":"project_m.md","description":"x","body":"x"}},{{"op":"prune","memory":"project_m.md","reason":"x"}}]}}';;
  unnamed) printf '{{"ops":[]}}';;
  locked) printf '{{"ops":[{{"op":"keep","trace":"feedback_t.md","type":"user","name":"x","description":"x","body":"x"}}]}}';;
  rearm) grep -q feedback_t2 "$0.log" || {{ printf 'sample: broke\n' >&2; exit 3; }}
    printf '{{"ops":[{{"op":"prune","trace":"feedback_t.md","reason":"x"}},{{"op":"prune","trace":"feedback_t2.md","reason":"x"}}]}}';;
  slow) echo $$ >> "$0.pid"; exec sleep 30;;
esac
"#
            ),
        ));
        // two headless episodes still to encode: no bank is consolidated before both are
        let episodes = ["a", "b"].map(|letter| {
            format!(
                r#"{{"at":"2026-11-09T08:00:00Z","interactive":false,"kind":"start","machine":"studio","session":"@{letter}"}}
{{"archived":"/sample","at":"2026-11-09T08:00:30Z","kind":"end","machine":"studio","outcome":"taken","session":"@{letter}"}}"#
            )
        });
        files.push(("ledger/2026/11/09.jsonl".to_owned(), episodes.join("\n")));
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let locked = format!("{root}/memories/locked");
        fs::set_permissions(&locked, Permissions::from_mode(0o555))?;
        let consolidator = format!("sh {stub} --model sample-model");
        let envs = [
            ("SANDMAN_CONSOLIDATE_BYTES", "600"),
            ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
            ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
            ("SANDMAN_TICK_MS", "10"),
        ];
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let (log, today) = (
            format!("{root}/run/serve.log"),
            format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?),
        );
        let stop = |mut daemon: Daemon| -> Outcome {
            same(
                &format!(
                    "{} {:?} {}",
                    kill("-TERM", &daemon.0.id().to_string())?,
                    daemon.0.wait()?.code(),
                    read(&log)
                        .lines()
                        .last()
                        .and_then(|line| line.get(28..))
                        .unwrap_or_default()
                ),
                r#"true Some(0) ,"event":"exit","reason":"signal TERM"}"#,
            )
        };
        let (daemon, _) = serve(
            &root,
            &[&envs[..], &[("SANDMAN_CONSOLIDATE_MS", "60000")]].concat(),
        )?;
        until(|| !read(&format!("{stub}.pid")).is_empty())?;
        stop(daemon)?;
        let rearm: Value = serde_json::from_str(
            read(&today)
                .lines()
                .find(|line| line.contains(r#""bank":"rearm""#))
                .ok_or("rearm")?,
        )?;
        let failed = rearm["at"].as_str().unwrap_or_default();
        until(|| date(&["+%Y-%m-%dT%H:%M:%SZ"]).is_ok_and(|now| now.as_str() > failed))?;
        plant(
            &root,
            &[(
                "traces/rearm/feedback_t2.md",
                &trace("T2", &date(&["+%Y-%m-%dT%H:%M:%SZ"])?, "f"),
            )],
        )?;
        let (again, _) = serve(
            &root,
            &[&envs[..], &[("SANDMAN_CONSOLIDATE_MS", "300")]].concat(),
        )?;
        until(|| read(&today).contains(r#""bank":"slow""#))?;
        stop(again)?;
        fs::set_permissions(&locked, Permissions::from_mode(0o755))?;
        // a rewrite line's digests by their length, the keep's checked against its copy below
        let mut digests = Vec::new();
        let lines = read(&today)
            .lines()
            .map(|line| {
                let mut entry: Value = serde_json::from_str(line)?;
                entry["at"] = json!(entry["at"].as_str().map(str::len));
                for from in entry
                    .get_mut("from")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    digests.push(from["digest"].as_str().unwrap_or_default().to_owned());
                    from["digest"] = json!(digests.last().map(String::len));
                }
                Ok(entry.to_string())
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        let fed = |id: Value, path: &str, letter: &str| {
            let sessions: Vec<String> = (!letter.is_empty())
                .then(|| format!("{ID}{letter}"))
                .into_iter()
                .collect();
            json!({"digest": 64u8, "id": id, "path": path, "sessions": sessions})
        };
        let rewrite = |op: &str, from: Vec<Value>, reason: Value, to: Value| {
            json!({"at": 20u8, "from": from, "kind": "rewrite", "machine": "studio", "model": "sample-model", "op": op, "reason": reason, "to": to}).to_string()
        };
        let cut = |file: &str, letter: &str, reason: &str| {
            rewrite(
                "prune",
                vec![fed(Value::Null, file, letter)],
                reason.into(),
                Value::Null,
            )
        };
        // a consolidated line's order: its notes and characters before, then after
        let line = |bank: &str, counts: [u8; 3], error: &str, order: [u16; 4]| {
            let mut entry = json!({
                "at": 20u8, "bank": bank, "kept": counts[0], "kind": "consolidate", "machine": "studio",
                "merged": counts[1], "outcome": "consolidated", "pruned": counts[2],
            });
            if error.is_empty() {
                entry["order"] = json!({"after": {"chars": order[3], "notes": order[2]}, "before": {"chars": order[1], "notes": order[0]}, "merges": 0u8});
            } else {
                (entry["error"], entry["outcome"]) = (error.into(), "failed".into());
            }
            entry.to_string()
        };
        let op = |text: &str| format!("output: not an op: {text}");
        let mut want: Vec<String> = ["a", "b"]
            .map(|letter| {
                format!(
                    r#"{{"at":20,"kind":"encode","machine":"studio","outcome":"skipped","session":"{ID}{letter}","traces":0}}"#
                )
            })
            .into();
        want.extend([
            rewrite(
                "keep",
                vec![fed("0a0a0a0a0a0a".into(), "traces/alpha/feedback_t_keep.md", "a")],
                Value::Null,
                json!({"id": "0a0a0a0a0a0a", "path": "alpha/project_sample_kept.md"}),
            ),
            rewrite(
                "merge",
                vec![
                    fed(Value::Null, "traces/alpha/feedback_t_merge.md", "b"),
                    fed("2c2c2c2c2c2c".into(), "alpha/project_m_merge.md", "c"),
                ],
                Value::Null,
                json!({"id": "2c2c2c2c2c2c", "path": "alpha/project_m_merge.md"}),
            ),
            cut("traces/alpha/feedback_t_prune.md", "c", "sample: says what project_m_merge.md says"),
            cut("alpha/reference_m_prune.md", "", "sample: superseded"),
            line("alpha", [1, 1, 2], "", [6, 1998, 3, 1520]),
            line("exit", [0; 3], "exit status: 3: sample: broke", [0; 4]),
            line("junk", [0; 3], "output: EOF while parsing a value at line 1 column 1", [0; 4]),
            line("shape", [0; 3], &op(r#"{"ops":{}}"#), [0; 4]),
            line("verb", [0; 3], &op(r#"{"op":"forget","trace":"feedback_t.md"}"#), [0; 4]),
            line(
                "field",
                [0; 3],
                &op(
                    r#"{"body":"x","description":"x","name":"x","op":"keep","trace":"feedback_t.md","type":"opinion"}"#,
                ), [0; 4]),
            line("ghost", [0; 3], &op(r#"{"op":"prune","reason":"x","trace":"feedback_nope.md"}"#), [0; 4]),
            line("twice", [0; 3], &op(r#"{"op":"prune","reason":"x","trace":"feedback_t.md"}"#), [0; 4]),
            line(
                "listed",
                [0; 3],
                &op(
                    r#"{"body":"x","description":"x","memory":"project_m.md","op":"merge","trace":"feedback_t.md"}"#,
                ), [0; 4]),
            line("again", [0; 3], &op(r#"{"memory":"project_m.md","op":"prune","reason":"x"}"#), [0; 4]),
            line("unnamed", [0; 3], "output: trace not named: feedback_t.md", [0; 4]),
            line("locked", [0; 3], "Permission denied (os error 13)", [0; 4]),
            line("rearm", [0; 3], "exit status: 3: sample: broke", [0; 4]),
            cut("traces/rearm/feedback_t.md", "d", "x"),
            cut("traces/rearm/feedback_t2.md", "f", "x"),
            line("rearm", [0, 0, 2], "", [2, 530, 0, 0]),
            line("slow", [0; 3], "timed out after 300 ms", [0; 4]),
        ]);
        same(&lines.join("\n"), &want.join("\n"))?;
        // what the stub read, run by run: the first whole, the rest by their bank
        let seen = read(&format!("{stub}.log"));
        let runs: Vec<&str> = seen.split("env 1 1\n").skip(1).collect();
        let banks: Vec<&str> = runs
            .iter()
            .map(|run| {
                run.rsplit_once("\n# bank\n")
                    .and_then(|(_, rest)| rest.lines().next())
                    .unwrap_or_default()
            })
            .collect();
        let block = |tag: &str, path: &str| {
            let file = alpha
                .iter()
                .find(|held| held.0 == path)
                .map_or("", |held| held.1.as_str());
            format!(
                "<{tag} file=\"{}\">\n{}\n</{tag}>\n",
                path.rsplit('/').next().unwrap_or_default(),
                file.trim_end().replace('@', ID)
            )
        };
        let mut order = vec!["alpha"];
        order.extend(failing);
        order.extend(["rearm", "slow"]);
        same(
            &format!("{}\n{banks:?}", runs.first().unwrap_or(&"")),
            &format!(
                "{}\n{}\n# bank\nalpha\n\n# traces\n{}{}{}\n# memories\n{}{}\n# listed\n- user_m_listed.md \u{b7} M listed \u{b7} sample: M listed\n\n{order:?}",
                include_str!("../src/prompts/consolidate.md"),
                include_str!("../src/prompts/consolidate.contract.md"),
                block("trace", "traces/alpha/feedback_t_keep.md"),
                block("trace", "traces/alpha/feedback_t_merge.md"),
                block("trace", "traces/alpha/feedback_t_prune.md"),
                block("memory", "memories/alpha/project_m_merge.md"),
                block("memory", "memories/alpha/reference_m_prune.md"),
            ),
        )?;
        for pid in read(&format!("{stub}.pid")).lines() {
            same(&kill("-0", pid)?.to_string(), "false")?;
        }
        // every file left, `.pruned/<day>/<HHMMSS>-` cut to `.pruned/`
        let aside_dir = format!(".pruned/{}/", date(&["+%Y/%m/%d"])?);
        let found = Command::new("find")
            .args(["memories", "traces", ".pruned", "-type", "f"])
            .current_dir(&root)
            .output()?;
        let mut left: Vec<String> = String::from_utf8(found.stdout)?
            .lines()
            .map(|path| {
                path.strip_prefix(&aside_dir)
                    .and_then(|rest| rest.get(7..))
                    .map_or_else(|| path.to_owned(), |rest| format!(".pruned/{rest}"))
            })
            .collect();
        left.sort();
        let mut kept: Vec<String> = [
            ".pruned/alpha-feedback_t_keep.md",
            ".pruned/alpha-feedback_t_merge.md",
            ".pruned/alpha-feedback_t_prune.md",
            ".pruned/alpha-ops.json",
            ".pruned/alpha-project_m_merge.md",
            ".pruned/alpha-reference_m_prune.md",
            ".pruned/rearm-feedback_t.md",
            ".pruned/rearm-feedback_t2.md",
            ".pruned/rearm-ops.json",
            "memories/again/project_m.md",
            "memories/alpha/project_m_merge.md",
            "memories/alpha/project_sample_kept.md",
            "memories/alpha/user_m_listed.md",
            "memories/listed/project_m.md",
            "memories/locked/project_m.md",
            "traces/quiet/feedback_new.md",
            "traces/quiet/feedback_old.md",
        ]
        .map(str::to_owned)
        .into();
        kept.extend(
            failing
                .iter()
                .filter(|bank| !["rearm"].contains(bank))
                .map(|bank| format!("traces/{bank}/feedback_t.md")),
        );
        kept.sort();
        same(&format!("{left:?}"), &format!("{kept:?}"))?;
        let bank = |file: &str| read(&format!("{root}/memories/alpha/{file}"));
        let made = bank("project_sample_kept.md");
        let now = made
            .lines()
            .find_map(|said| said.strip_prefix("source: consolidate "))
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_default();
        let aside = |file: &str| -> io::Result<String> {
            let dir = format!("{root}/{aside_dir}");
            let path = fs::read_dir(&dir)?
                .flatten()
                .map(|entry| entry.path())
                .find(|path| path.to_string_lossy().ends_with(file))
                .unwrap_or_default();
            fs::read_to_string(path)
        };
        // the keep's digest is the SHA-256 of the trace as it stood, its copy under `.pruned/`
        let copy = fs::read_dir(format!("{root}/{aside_dir}"))?
            .flatten()
            .map(|kid| kid.path())
            .find(|path| path.to_string_lossy().ends_with("alpha-feedback_t_keep.md"))
            .ok_or("no copy")?;
        let summed = Command::new("shasum")
            .args(["-a", "256"])
            .arg(&copy)
            .output()?;
        same(
            String::from_utf8(summed.stdout)?
                .split(' ')
                .next()
                .unwrap_or_default(),
            digests.first().map_or("", String::as_str),
        )?;
        let source = |letter: &str| {
            format!("source: consolidate <now> \u{b7} {ID}{letter} \u{b7} model=sample-model")
        };
        same(
            &format!(
                "{}{}{}{}{}",
                made.replace(now, "<now>"),
                bank("project_m_merge.md").replace(now, "<now>"),
                aside("alpha-project_m_merge.md")?,
                aside("alpha-feedback_t_keep.md")?,
                aside("alpha-ops.json")?
            ),
            &format!(
                "---\nid: 0a0a0a0a0a0a\nname: Sample: kept\ndescription: sample: kept\ntype: project\ncreated: 2026-11-01T01:00:00Z\nabout: /work/alpha\nsession: {ID}a\nfrom: 1b1b1b1b1b1b\nsessions: {ID}a\n{}\n---\n\nsample: kept body\n---\nid: 2c2c2c2c2c2c\nname: M merge\ndescription: sample: merged\ntype: project\ncreated: 2026-10-01T00:00:00Z\nrecall: pin\nsessions: {ID}b {ID}c\n{}\nupdated: <now>\n---\n\nsample: merged body\n{}{}{}\n",
                source("a"),
                source("b"),
                alpha[3].1.replace('@', ID),
                alpha[0].1.replace('@', ID),
                serde_json::from_str::<Value>(&format!("{{\"ops\":[{keep},{merge},{prunes}]}}"))?
            ),
        )?;
        let chart: Value = serde_json::from_str(
            sandman(
                &[("SANDMAN_MACHINE", "studio"), ("SANDMAN_ROOT", &root)],
                &["chart"],
                "",
            )?
            .get(2..)
            .unwrap_or_default(),
        )?;
        let sources: Vec<String> = chart["memories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|memory| memory["bank"] == "alpha")
            .map(|memory| {
                format!(
                    "{} {} {} {}",
                    memory["file"], memory["source"], memory["session"], memory["sessions"]
                )
            })
            .collect();
        same(
            &format!("{sources:?}"),
            &format!(
                "{:?}",
                [
                    format!(r#""project_m_merge.md" "consolidate" "{ID}b" ["{ID}b","{ID}c"]"#),
                    format!(r#""project_sample_kept.md" "consolidate" "{ID}a" ["{ID}a"]"#),
                    r#""user_m_listed.md" "other" null []"#.to_owned(),
                ]
            ),
        )
    }

    /// Order within a bank (docs/index.html#cycle-rewrite), a bank with no trace consolidated for
    /// its judged notes: two memories merged into a new note (`from:` its parents, no sessions),
    /// one retitled and one revised (the same id continuing), one pruned; `# judged` lists the
    /// verdicts outstanding, by path or id, and the line carries the order measure. A revise of a
    /// note no verdict names fails its bank; a bank consolidated since its verdict waits; `check`
    /// holds over what is left.
    #[test]
    fn order() -> Outcome {
        let root = temp("order")?;
        let stub = format!("{root}/stub.sh");
        let note = |id: &str, name: &str, kind: &str, rest: &str| {
            format!(
                "---\nid: {id}\nname: {name}\ndescription: sample: {name}\ntype: {kind}\ncreated: 2026-11-01T00:00:00Z\n{rest}source: remember 2026-11-01T00:00:00Z \u{b7} -\n---\n\nsample: {name} body\n"
            )
        };
        let alpha = [
            (
                "feedback_a.md",
                note("a1a1a1a1a1a1", "A", "feedback", "sessions: @a\n"),
            ),
            (
                "feedback_b.md",
                note("b2b2b2b2b2b2", "B", "feedback", "sessions: @b\n"),
            ),
            (
                "project_old_name.md",
                note("c3c3c3c3c3c3", "Old", "project", "origin: hand\n"),
            ),
            (
                "reference_port.md",
                note("d4d4d4d4d4d4", "Port", "reference", "sessions: @c\n"),
            ),
            (
                "reference_stale.md",
                note(
                    "e5e5e5e5e5e5",
                    "Stale",
                    "reference",
                    "updated: 2026-11-04T00:00:00Z\nsessions: @d\n",
                ),
            ),
        ];
        let mut files: Vec<(String, String)> = alpha
            .iter()
            .map(|file| (format!("memories/alpha/{}", file.0), file.1.clone()))
            .collect();
        for (path, id) in [
            ("beta/reference_x.md", "f6f6f6f6f6f6"),
            ("unjudged/project_y.md", "0b0b0b0b0b0b"),
            ("unjudged/reference_x.md", "1c1c1c1c1c1c"),
        ] {
            files.push((
                format!("memories/{path}"),
                note(id, "X", "reference", "origin: hand\n"),
            ));
        }
        let verdict = |at: &str, file: &str, id: &str, verdict: &str, why: &str| {
            json!({"at": at, "by": "agent", "file": file, "id": id, "kind": "rethink", "session": null, "verdict": verdict, "why": if why.is_empty() { Value::Null } else { why.into() }}).to_string()
        };
        // judged: the port by path, the stale note by id under an older path and since its
        // update; a used verdict and one before the stale note's update judge nothing
        files.push((
            "ledger/2026/11/05.jsonl".to_owned(),
            [
                verdict("2026-11-03T00:00:00Z", "alpha/reference_stale.md", "e5e5e5e5e5e5", "wrong", ""),
                verdict("2026-11-05T00:00:00Z", "alpha/reference_port.md", "d4d4d4d4d4d4", "wrong", "sample: the port is 8080"),
                verdict("2026-11-05T00:01:00Z", "alpha/reference_old.md", "e5e5e5e5e5e5", "stale", ""),
                verdict("2026-11-05T00:02:00Z", "alpha/feedback_a.md", "a1a1a1a1a1a1", "used", ""),
                verdict("2026-11-05T00:03:00Z", "beta/reference_x.md", "f6f6f6f6f6f6", "stale", ""),
                r#"{"at":"2026-11-05T00:04:00Z","bank":"beta","kind":"consolidate","outcome":"failed"}"#.to_owned(),
                verdict("2026-11-06T00:00:00Z", "unjudged/reference_x.md", "1c1c1c1c1c1c", "stale", ""),
            ]
            .join("\n"),
        ));
        let ops = r#"{"op":"merge","memories":["feedback_a.md","feedback_b.md"],"type":"feedback","name":"Sample: merged","description":"sample: merged","body":"sample: merged body"},{"op":"retitle","memory":"project_old_name.md","name":"Sample: new name","description":"sample: retitled"},{"op":"revise","memory":"reference_port.md","description":"sample: revised","body":"sample: the port is 8080"},{"op":"prune","memory":"reference_stale.md","reason":"sample: stale"}"#;
        files.push((
            "stub.sh".to_owned(),
            format!(
                r#"case $(tee -a "$0.log" | sed -n '/^# bank$/{{n;p;}}' | tail -n 1) in
  alpha) printf '%s' '{{"ops":[{ops}]}}';;
  unjudged) printf '{{"ops":[{{"op":"revise","memory":"project_y.md","description":"x","body":"x"}}]}}';;
esac
"#
            ),
        ));
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let before: usize = alpha
            .iter()
            .map(|file| file.1.replace('@', ID).chars().count())
            .sum();
        let consolidator = format!("sh {stub} --model sample-model");
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let (mut daemon, _) = serve(
            &root,
            &[
                ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
                ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        until(|| read(&today).contains(r#""bank":"unjudged""#))?;
        // a TERM, so its coverage counts
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let bank = |file: &str| read(&format!("{root}/memories/alpha/{file}"));
        let merged = bank("feedback_sample_merged.md");
        let minted = merged
            .lines()
            .find_map(|said| said.strip_prefix("id: "))
            .unwrap_or_default();
        let now = merged
            .lines()
            .find_map(|said| said.strip_prefix("created: "))
            .unwrap_or_default();
        let after: usize = [
            "feedback_sample_merged.md",
            "project_sample_new_name.md",
            "reference_port.md",
        ]
        .iter()
        .map(|file| bank(file).chars().count())
        .sum();
        let fed = |id: &str, file: &str, letter: &str| {
            let sessions: Vec<String> = (!letter.is_empty())
                .then(|| format!("{ID}{letter}"))
                .into_iter()
                .collect();
            json!({"digest": 64u8, "id": id, "path": format!("alpha/{file}"), "sessions": sessions})
        };
        let rewrite = |op: &str, from: Vec<Value>, reason: Value, to: Value| {
            json!({"at": "A", "from": from, "kind": "rewrite", "machine": "studio", "model": "sample-model", "op": op, "reason": reason, "to": to}).to_string()
        };
        let to = |id: &str, file: &str| json!({"id": id, "path": format!("alpha/{file}")});
        let lines: Vec<String> = read(&today)
            .lines()
            .map(|line| {
                let mut entry: Value = serde_json::from_str(&line.replace(minted, "<id>"))?;
                entry["at"] = "A".into();
                for from in entry
                    .get_mut("from")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    from["digest"] = json!(from["digest"].as_str().map(str::len));
                }
                Ok(entry.to_string())
            })
            .collect::<Result<_, serde_json::Error>>()?;
        same(
            &lines.join("\n"),
            &[
                rewrite("merge", vec![fed("a1a1a1a1a1a1", "feedback_a.md", "a"), fed("b2b2b2b2b2b2", "feedback_b.md", "b")], Value::Null, to("<id>", "feedback_sample_merged.md")),
                rewrite("retitle", vec![fed("c3c3c3c3c3c3", "project_old_name.md", "")], Value::Null, to("c3c3c3c3c3c3", "project_sample_new_name.md")),
                rewrite("revise", vec![fed("d4d4d4d4d4d4", "reference_port.md", "c")], Value::Null, to("d4d4d4d4d4d4", "reference_port.md")),
                rewrite("prune", vec![fed("e5e5e5e5e5e5", "reference_stale.md", "d")], "sample: stale".into(), Value::Null),
                json!({"at": "A", "bank": "alpha", "kept": 0u8, "kind": "consolidate", "machine": "studio", "merged": 1u8, "order": {"after": {"chars": after, "notes": 3u8}, "before": {"chars": before, "notes": 5u8}, "merges": 1u8}, "outcome": "consolidated", "pruned": 1u8}).to_string(),
                json!({"at": "A", "bank": "unjudged", "error": r#"output: not an op: {"body":"x","description":"x","memory":"project_y.md","op":"revise"}"#, "kept": 0u8, "kind": "consolidate", "machine": "studio", "merged": 0u8, "outcome": "failed", "pruned": 0u8}).to_string(),
            ]
            .join("\n"),
        )?;
        // alpha's input: no trace, the verdicts it answers to after its memories
        let seen = read(&format!("{stub}.log"));
        same(
            seen.split_once("\n# bank\nalpha\n\n# traces\n\n# memories\n")
                .and_then(|pair| pair.1.split_once("\n# judged\n"))
                .map_or("", |pair| pair.1)
                .split("You consolidate")
                .next()
                .unwrap_or_default(),
            "- reference_port.md \u{b7} wrong \u{b7} sample: the port is 8080\n- reference_stale.md \u{b7} stale \u{b7} -\n",
        )?;
        let stamp = format!("source: consolidate {now} \u{b7} - \u{b7} model=sample-model");
        same(
            &format!(
                "{merged}{}{}",
                bank("project_sample_new_name.md"),
                bank("reference_port.md")
            ),
            &format!(
                "---\nid: {minted}\nname: Sample: merged\ndescription: sample: merged\ntype: feedback\ncreated: {now}\nfrom: a1a1a1a1a1a1 b2b2b2b2b2b2\n{stamp}\n---\n\nsample: merged body\n---\nid: c3c3c3c3c3c3\nname: Sample: new name\ndescription: sample: retitled\ntype: project\ncreated: 2026-11-01T00:00:00Z\norigin: hand\nsource: remember 2026-11-01T00:00:00Z \u{b7} -\n---\n\nsample: Old body\n---\nid: d4d4d4d4d4d4\nname: Port\ndescription: sample: revised\ntype: reference\ncreated: 2026-11-01T00:00:00Z\nsessions: {ID}c\n{stamp}\nupdated: {now}\n---\n\nsample: the port is 8080\n"
            ),
        )?;
        same(
            &sandman(&[("SANDMAN_ROOT", &root)], &["check"], "")?,
            "0\ncheck: 6 notes, 0 held, 0 released: clean\n",
        )
    }

    /// Across banks: a bank keeps its trace, rehomes a memory to another bank (the same id
    /// continuing) and graduates two into a trace under `traces/@clocks/` (a new id, `from:` the
    /// two, which end); the topic's consolidate merges that trace into its page, `from:` carried.
    /// Each input lists `# elsewhere`, the notes of other banks whose cached embedding is near one
    /// sent, nearest first; a rehome to a bank not on disk fails its bank; `check` holds over what
    /// is left.
    #[test]
    fn across() -> Outcome {
        let root = temp("across")?;
        let model = format!("{root}/stub.sh");
        let note = |id: &str, name: &str, kind: &str, rest: &str, body: &str| {
            format!(
                "---\nid: {id}\nname: {name}\ndescription: sample: {name}\ntype: {kind}\ncreated: 2026-11-01T00:00:00Z\n{rest}source: remember 2026-11-01T00:00:00Z \u{b7} -\n---\n\nsample: {body}\n"
            )
        };
        let hand = "origin: hand\n";
        let zone = note(
            "2b2b2b2b2b2b",
            "Clock zone",
            "feedback",
            hand,
            "the clock zone",
        );
        let page = note(
            "8b8b8b8b8b8b",
            "Clock page",
            "knowledge",
            "topic: clocks\norigin: hand\n",
            "clock page",
        );
        let mut files: Vec<(String, String)> = vec![
            (
                "traces/alpha/feedback_clock.md".to_owned(),
                note(
                    "1a1a1a1a1a1a",
                    "Clock trace",
                    "feedback",
                    "session: @a\n",
                    "a clock trace",
                )
                .replace(
                    "created: 2026-11-01T00:00:00Z",
                    "created: 2026-11-01T01:00:00Z",
                ),
            ),
            ("memories/alpha/feedback_tz.md".to_owned(), zone.clone()),
            (
                "memories/alpha/reference_clock_a.md".to_owned(),
                note(
                    "3c3c3c3c3c3c",
                    "Clock A",
                    "reference",
                    "sessions: @b\n",
                    "clock a",
                ),
            ),
            (
                "memories/alpha/reference_clock_b.md".to_owned(),
                note(
                    "4d4d4d4d4d4d",
                    "Clock B",
                    "reference",
                    "sessions: @c\n",
                    "clock b",
                ),
            ),
            ("knowledge/clocks/knowledge_clock.md".to_owned(), page),
            (
                "traces/astray/feedback_t.md".to_owned(),
                note("9c9c9c9c9c9c", "Astray", "feedback", hand, "deploy astray").replace(
                    "created: 2026-11-01T00:00:00Z",
                    "created: 2026-11-01T02:00:00Z",
                ),
            ),
        ];
        // near alpha's: one (cosine 1) and first's (0.82); delta's and astray's are far
        for (path, id, name, body) in [
            ("astray/project_x.md", "0d0d0d0d0d0d", "X", "deploy x"),
            (
                "delta/project_deploy.md",
                "7a7a7a7a7a7a",
                "Deploy",
                "deploy",
            ),
            (
                "first/project_clock_beta.md",
                "6f6f6f6f6f6f",
                "Clock pair",
                "clock beta",
            ),
            (
                "omega/project_clock_one.md",
                "5e5e5e5e5e5e",
                "Clock one",
                "clock one",
            ),
        ] {
            files.push((
                format!("memories/{path}"),
                note(id, name, "project", hand, body),
            ));
        }
        let alpha = r#"{"op":"keep","trace":"feedback_clock.md","type":"feedback","name":"Sample: clock kept","description":"sample: clock kept","body":"sample: kept clock"},{"op":"rehome","memory":"feedback_tz.md","bank":"omega"},{"op":"graduate","memories":["reference_clock_a.md","reference_clock_b.md"],"topic":"clocks","type":"knowledge","name":"Sample: clocks","description":"sample: clocks","body":"sample: clock knowledge","reason":"sample: one subject"}"#;
        // `?clocks`: `plant` reads an `@` as the session prefix
        files.push((
            "stub.sh".to_owned(),
            format!(
                r#"case $(tee -a "$0.log" | sed -n '/^# bank$/{{n;p;}}' | tail -n 1) in
  alpha) printf '%s' '{{"ops":[{alpha}]}}';;
  astray) printf '%s' '{{"ops":[{{"op":"prune","trace":"feedback_t.md","reason":"x"}},{{"op":"rehome","memory":"project_x.md","bank":"nowhere"}}]}}';;
  ?clocks) printf '%s' '{{"ops":[{{"op":"merge","trace":"knowledge_sample_clocks.md","memory":"knowledge_clock.md","description":"sample: clock page merged","body":"sample: clock page body"}}]}}';;
esac
"#
            ),
        ));
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let consolidator = format!("sh {model} --model sample-model");
        let curl = stub(&root)?;
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let (mut daemon, _) = serve(
            &root,
            &[
                ("PATH", curl.as_str()),
                ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
                ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        until(|| read(&today).contains(r#""bank":"@clocks""#))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let parsed: Vec<Value> = read(&today)
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let graduated = parsed
            .iter()
            .find(|line| line["op"] == "graduate")
            .and_then(|line| line["to"]["id"].as_str())
            .unwrap_or_default()
            .to_owned();
        let lines: Vec<String> = parsed
            .iter()
            .map(|line| {
                let mut shown = line.clone();
                shown["at"] = "A".into();
                for from in shown
                    .get_mut("from")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    from["digest"] = json!(from["digest"].as_str().map(str::len));
                }
                if line["order"].is_object() {
                    shown["order"] = format!(
                        "{}>{}",
                        line["order"]["before"]["notes"], line["order"]["after"]["notes"]
                    )
                    .into();
                }
                shown.to_string().replace(&graduated, "<id>")
            })
            .collect();
        let fed = |id: &str, path: &str, letter: &str| {
            let sessions: Vec<String> = (!letter.is_empty())
                .then(|| format!("{ID}{letter}"))
                .into_iter()
                .collect();
            json!({"digest": 64u8, "id": id, "path": path, "sessions": sessions})
        };
        let rewrite = |op: &str, from: Vec<Value>, reason: Value, to: [&str; 2]| {
            json!({"at": "A", "from": from, "kind": "rewrite", "machine": "studio", "model": "sample-model", "op": op, "reason": reason, "to": {"id": to[0], "path": to[1]}}).to_string()
        };
        let line = |bank: &str, counts: [u8; 3], order: &str| {
            json!({"at": "A", "bank": bank, "kept": counts[0], "kind": "consolidate", "machine": "studio", "merged": counts[1], "order": order, "outcome": "consolidated", "pruned": counts[2]}).to_string()
        };
        same(
            &lines.join("\n"),
            &[
                rewrite("keep", vec![fed("1a1a1a1a1a1a", "traces/alpha/feedback_clock.md", "a")], Value::Null, ["1a1a1a1a1a1a", "alpha/feedback_sample_clock_kept.md"]),
                rewrite("rehome", vec![fed("2b2b2b2b2b2b", "alpha/feedback_tz.md", "")], Value::Null, ["2b2b2b2b2b2b", "omega/feedback_clock_zone.md"]),
                rewrite(
                    "graduate",
                    vec![fed("3c3c3c3c3c3c", "alpha/reference_clock_a.md", "b"), fed("4d4d4d4d4d4d", "alpha/reference_clock_b.md", "c")],
                    "sample: one subject".into(),
                    ["<id>", "traces/@clocks/knowledge_sample_clocks.md"],
                ),
                line("alpha", [1, 0, 0], "4>1"),
                json!({"at": "A", "bank": "astray", "error": r#"output: not an op: {"bank":"nowhere","memory":"project_x.md","op":"rehome"}"#, "kept": 0u8, "kind": "consolidate", "machine": "studio", "merged": 0u8, "outcome": "failed", "pruned": 0u8}).to_string(),
                rewrite(
                    "merge",
                    vec![fed("<id>", "traces/@clocks/knowledge_sample_clocks.md", ""), fed("8b8b8b8b8b8b", "knowledge/clocks/knowledge_clock.md", "")],
                    Value::Null,
                    ["8b8b8b8b8b8b", "knowledge/clocks/knowledge_clock.md"],
                ),
                line("@clocks", [0, 1, 0], "2>1"),
            ]
            .join("\n"),
        )?;
        // each input's `# elsewhere`, by run: alpha's, astray's, the topic's
        let seen = read(&format!("{model}.log"));
        let near: Vec<&str> = seen
            .split("\n# elsewhere\n")
            .skip(1)
            .map(|rest| rest.split("You consolidate").next().unwrap_or_default())
            .collect();
        let item =
            |path: &str, name: &str| format!("- {path} \u{b7} {name} \u{b7} sample: {name}\n");
        same(
            &format!("{near:?}"),
            &format!(
                "{:?}",
                [
                    [item("omega/project_clock_one.md", "Clock one"), item("knowledge/clocks/knowledge_clock.md", "Clock page"), item("first/project_clock_beta.md", "Clock pair")].concat(),
                    item("delta/project_deploy.md", "Deploy"),
                    [
                        "- alpha/feedback_sample_clock_kept.md \u{b7} Sample: clock kept \u{b7} sample: clock kept\n".to_owned(),
                        item("omega/feedback_clock_zone.md", "Clock zone"),
                        item("omega/project_clock_one.md", "Clock one"),
                        item("first/project_clock_beta.md", "Clock pair"),
                    ]
                    .concat(),
                ]
            ),
        )?;
        // the rehome as it was, in its new bank; the graduation's trace as the topic took it; the
        // page continuing, its `from:` the graduation's
        let aside = fs::read_dir(format!("{root}/.pruned/{}", date(&["+%Y/%m/%d"])?))?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.to_string_lossy()
                    .ends_with("@clocks-knowledge_sample_clocks.md")
            })
            .ok_or("no copy")?;
        let trace = fs::read_to_string(aside)?;
        let stamp = |text: &str| {
            text.lines()
                .find_map(|said| said.strip_prefix("source: consolidate "))
                .and_then(|rest| rest.split(' ').next())
                .unwrap_or_default()
                .to_owned()
        };
        let merged = read(&format!("{root}/knowledge/clocks/knowledge_clock.md"));
        let (made, then) = (stamp(&trace), stamp(&merged));
        same(
            &format!(
                "{}{trace}{merged}",
                read(&format!("{root}/memories/omega/feedback_clock_zone.md"))
            ),
            &format!(
                "{zone}---\nid: {graduated}\nname: Sample: clocks\ndescription: sample: clocks\ntype: knowledge\ncreated: {made}\ntopic: clocks\nfrom: 3c3c3c3c3c3c 4d4d4d4d4d4d\nsource: consolidate {made} \u{b7} - \u{b7} model=sample-model\n---\n\nsample: clock knowledge\n---\nid: 8b8b8b8b8b8b\nname: Clock page\ndescription: sample: clock page merged\ntype: knowledge\ncreated: 2026-11-01T00:00:00Z\ntopic: clocks\nfrom: 3c3c3c3c3c3c 4d4d4d4d4d4d\nsource: consolidate {then} \u{b7} - \u{b7} model=sample-model\nupdated: {then}\n---\n\nsample: clock page body\n"
            ),
        )?;
        same(
            &sandman(&[("SANDMAN_ROOT", &root)], &["check"], "")?,
            "0\ncheck: 8 notes, 0 held, 0 released: clean\n",
        )
    }

    /// The knowledge store end to end. One episode's three traces split: the memory into the bank
    /// of its cwd, the knowledge and the playbook into the topic's `traces/@launchd/`; a knowledge
    /// type without a topic fails its episode. The topic consolidates as a bank does, into
    /// `knowledge/launchd/`: keeps start its pages, then a later episode's playbook trace merges
    /// into the page, rewritten whole. `remember` writes a playbook trace by topic (a topic alone
    /// means knowledge) and refuses a bad topic; recall ranks pages and their traces under the
    /// topic's label; `show` reads a page; `chart` lists it.
    #[test]
    fn knowledge() -> Outcome {
        let root = fs::canonicalize(temp("knowledge")?)?
            .to_str()
            .ok_or("root")?
            .to_owned();
        let (work, encoder, consolidator) = (
            format!("{root}/work"),
            format!("{root}/encode.sh"),
            format!("{root}/consolidate.sh"),
        );
        fs::create_dir_all(&work)?;
        let card = |kind: &str, name: &str, body: &str, topic: &str| {
            json!({"type": kind, "name": name, "description": format!("sample: {name}"), "body": body, "topic": topic}).to_string()
        };
        let (fact, steps, fixed) = (
            card(
                "knowledge",
                "Launchd ExitTimeOut kills",
                "sample: past ExitTimeOut the job is SIGKILLed.",
                "launchd",
            ),
            card(
                "playbook",
                "Swap a launchd daemon",
                "When: sample.\n\nSteps:\n1. sample: bootout, then bootstrap\n\nWatch for: sample.",
                "launchd",
            ),
            card(
                "playbook",
                "Swap a launchd daemon",
                "When: sample.\n\nSteps:\n1. sample: kickstart -k\n\nWatch for: sample: bootout raced KeepAlive (2026-11-10).",
                "launchd",
            ),
        );
        let memory = json!({"type": "feedback", "name": "Sample: terse", "description": "sample: terse", "body": "sample: terse", "about": null, "topic": "ignored"});
        let page = r#"{"op":"keep","trace":"playbook_swap_a_launchd_daemon.md","type":"playbook","name":"Swap a launchd daemon","description":"launchd: swap a running daemon","body":"When: sample.\n\nSteps:\n1. sample: bootout, then bootstrap\n\nWatch for: sample."}"#;
        let merge = r#"{"op":"merge","trace":"playbook_swap_a_launchd_daemon.md","memory":"playbook_swap_a_launchd_daemon.md","description":"launchd: swap a running daemon with kickstart -k","body":"When: sample.\n\nSteps:\n1. sample: kickstart -k\n\nWatch for: sample: bootout raced KeepAlive (2026-11-10)."}"#;
        for (path, text) in [
            (
                encoder.clone(),
                format!(
                    "case $(sed -n 's/^user: case //p') in\n  a) printf '%s' '{{\"traces\":[{memory},{fact},{steps}]}}';;\n  b) printf '%s' '{{\"traces\":[{fixed}]}}';;\n  c) printf '%s' '{{\"traces\":[{{\"type\":\"knowledge\",\"name\":\"x\",\"description\":\"x\",\"body\":\"x\"}}]}}';;\nesac\n"
                ),
            ),
            (
                consolidator.clone(),
                format!(
                    "input=$(cat)\ncase $(printf '%s\\n' \"$input\" | sed -n '/^# bank$/{{n;p;}}' | tail -n 1) in\n  @launchd) case ${{input##*'# bank'}} in *'# memories'*) printf '%s' '{{\"ops\":[{merge}]}}';; *) printf '%s' '{{\"ops\":[{{\"op\":\"keep\",\"trace\":\"knowledge_launchd_exittimeout_kills.md\",\"type\":\"knowledge\",\"name\":\"Launchd ExitTimeOut\",\"description\":\"launchd: a job past ExitTimeOut is killed\",\"body\":\"sample: SIGKILL past ExitTimeOut.\"}},{page}]}}';; esac;;\n  *) printf '%s' '{{\"ops\":[{{\"op\":\"prune\",\"trace\":\"feedback_sample_terse.md\",\"reason\":\"x\"}}]}}';;\nesac\n"
                ),
            ),
        ] {
            fs::write(path, text)?;
        }
        let episode = |letter: &str, minute: u8| -> io::Result<String> {
            let archived = format!("{root}/archive/{letter}.jsonl");
            fs::create_dir_all(format!("{root}/archive"))?;
            fs::write(
                &archived,
                json!({"type": "user", "cwd": work, "message": {"content": format!("case {letter}")}}).to_string(),
            )?;
            Ok(format!(
                "{{\"at\":\"2026-11-09T08:{minute:02}:00Z\",\"interactive\":true,\"kind\":\"start\",\"machine\":\"studio\",\"session\":\"{ID}{letter}\"}}\n{{\"archived\":\"{archived}\",\"at\":\"2026-11-09T08:{minute:02}:30Z\",\"kind\":\"end\",\"machine\":\"studio\",\"outcome\":\"taken\",\"session\":\"{ID}{letter}\"}}\n"
            ))
        };
        fs::create_dir_all(format!("{root}/ledger/2026/11"))?;
        fs::write(
            format!("{root}/ledger/2026/11/09.jsonl"),
            [episode("a", 0)?, episode("c", 1)?].concat(),
        )?;
        let (encoding, consolidating) = (format!("sh {encoder}"), format!("sh {consolidator}"));
        let (mut daemon, _) = serve(
            &root,
            &[
                ("HOME", root.as_str()),
                ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
                ("SANDMAN_CONSOLIDATOR", consolidating.as_str()),
                ("SANDMAN_ENCODER", encoding.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let consolidated = |count: usize| read(&today).matches("\"consolidate\"").count() == count;
        until(|| consolidated(2))?;
        // the next episode, once the first is consolidated
        fs::write(format!("{root}/ledger/2026/11/10.jsonl"), episode("b", 2)?)?;
        until(|| consolidated(3))?;
        // TERM, not the guard's KILL: a killed daemon writes no coverage
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let parsed = read(&today)
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, serde_json::Error>>()?;
        // the rewrite lines apart, below; an encode's ids counted
        let lines: Vec<String> = parsed
            .iter()
            .filter(|entry| entry["kind"] != "rewrite")
            .map(|entry| {
                let mut shown = entry.clone();
                shown["at"] = "A".into();
                if let Some(ids) = entry["ids"].as_array() {
                    shown["ids"] = ids.len().into();
                }
                // the characters ride on the temp root's length: the notes only
                if entry["order"].is_object() {
                    shown["order"] = format!(
                        "{}>{}",
                        entry["order"]["before"]["notes"], entry["order"]["after"]["notes"]
                    )
                    .into();
                }
                shown.to_string()
            })
            .collect();
        let bank = work.replace(|letter: char| !letter.is_ascii_alphanumeric(), "-");
        let line = |key: &str, counts: [u8; 3], order: &str| {
            format!(
                r#"{{"at":"A","bank":"{key}","kept":{},"kind":"consolidate","machine":"studio","merged":{},"order":"{order}","outcome":"consolidated","pruned":{}}}"#,
                counts[0], counts[1], counts[2]
            )
        };
        same(
            &lines.join("\n"),
            &[
                format!(r#"{{"at":"A","ids":3,"kind":"encode","machine":"studio","outcome":"encoded","session":"{ID}a","traces":3}}"#),
                format!(
                    r#"{{"at":"A","error":"output: not a trace: {{\"body\":\"x\",\"description\":\"x\",\"name\":\"x\",\"type\":\"knowledge\"}}","kind":"encode","machine":"studio","outcome":"failed","session":"{ID}c","traces":0}}"#
                ),
                line(&bank, [0, 0, 1], "1>0"),
                line("@launchd", [2, 0, 0], "2>2"),
                format!(r#"{{"at":"A","ids":1,"kind":"encode","machine":"studio","outcome":"encoded","session":"{ID}b","traces":1}}"#),
                line("@launchd", [0, 1, 0], "3>2"),
            ]
            .join("\n"),
        )?;
        // the ids carry through: a keep continues its trace, b's merge ends its trace into the page
        // a's keep made; each id named by the encode that minted it, `<session><n>`
        let mut named = BTreeMap::new();
        for entry in parsed.iter().filter(|entry| entry["kind"] == "encode") {
            for (at, id) in entry["ids"].as_array().into_iter().flatten().enumerate() {
                let session = entry["session"]
                    .as_str()
                    .and_then(|said| said.strip_prefix(ID))
                    .unwrap_or_default();
                drop(named.insert(id.to_string(), format!("{session}{at}")));
            }
        }
        let name = |id: &Value| {
            named
                .get(&id.to_string())
                .cloned()
                .unwrap_or_else(|| id.to_string())
        };
        let rewrites: Vec<String> = parsed
            .iter()
            .filter(|entry| entry["kind"] == "rewrite")
            .map(|rewritten| {
                let from: Vec<String> = rewritten["from"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|entry| name(&entry["id"]))
                    .collect();
                format!(
                    "{} {} into {} {}",
                    rewritten["op"],
                    from.join(","),
                    name(&rewritten["to"]["id"]),
                    rewritten["to"]["path"]
                )
            })
            .collect();
        same(
            &rewrites.join("\n"),
            &[
                r#""prune" a0 into null null"#,
                r#""keep" a1 into a1 "knowledge/launchd/knowledge_launchd_exittimeout.md""#,
                r#""keep" a2 into a2 "knowledge/launchd/playbook_swap_a_launchd_daemon.md""#,
                r#""merge" b0,a2 into a2 "knowledge/launchd/playbook_swap_a_launchd_daemon.md""#,
            ]
            .join("\n"),
        )?;
        // every file the pipeline left, `.pruned/<day>/<HHMMSS>-[<n>-]` cut to `.pruned/`
        let aside_dir = format!(".pruned/{}/", date(&["+%Y/%m/%d"])?);
        let found = Command::new("find")
            .args(["knowledge", "memories", "traces", ".pruned", "-type", "f"])
            .current_dir(&root)
            .output()?;
        let mut left: Vec<String> = String::from_utf8(found.stdout)?
            .lines()
            .map(|path| {
                path.strip_prefix(&aside_dir)
                    .and_then(|rest| rest.get(7..))
                    .map_or_else(
                        || path.to_owned(),
                        |rest| {
                            let unclashed = rest
                                .split_once('-')
                                .filter(|pair| pair.0.parse::<u8>().is_ok());
                            format!(".pruned/{}", unclashed.map_or(rest, |pair| pair.1))
                        },
                    )
            })
            .collect();
        left.sort();
        let mut want = [
            ".pruned/@launchd-knowledge_launchd_exittimeout_kills.md",
            ".pruned/@launchd-ops.json",
            ".pruned/@launchd-ops.json",
            ".pruned/@launchd-playbook_swap_a_launchd_daemon.md",
            ".pruned/@launchd-playbook_swap_a_launchd_daemon.md",
            ".pruned/@launchd-playbook_swap_a_launchd_daemon.md",
            "knowledge/launchd/knowledge_launchd_exittimeout.md",
            "knowledge/launchd/playbook_swap_a_launchd_daemon.md",
        ]
        .map(str::to_owned)
        .to_vec();
        want.extend([
            format!(".pruned/{bank}-feedback_sample_terse.md"),
            format!(".pruned/{bank}-ops.json"),
        ]);
        want.sort();
        same(&format!("{left:?}"), &format!("{want:?}"))?;
        let playbook = read(&format!(
            "{root}/knowledge/launchd/playbook_swap_a_launchd_daemon.md"
        ));
        let stamp = |field: &str| {
            playbook
                .lines()
                .find_map(|said| said.strip_prefix(field))
                .unwrap_or_default()
                .to_owned()
        };
        let (created, updated) = (stamp("created: "), stamp("updated: "));
        same(
            &masked(
                &playbook
                    .replace(&format!("created: {created}"), "created: <created>")
                    .replace(&updated, "<updated>"),
            ),
            &format!(
                "---\nid: <id>\nname: Swap a launchd daemon\ndescription: launchd: swap a running daemon with kickstart -k\ntype: playbook\ncreated: <created>\ntopic: launchd\nsession: {ID}a\narchived: {root}/archive/a.jsonl\nsessions: {ID}a {ID}b\nsource: consolidate <updated> \u{b7} {ID}b \u{b7} model=sh\nupdated: <updated>\n---\n\nWhen: sample.\n\nSteps:\n1. sample: kickstart -k\n\nWatch for: sample: bootout raced KeepAlive (2026-11-10).\n"
            ),
        )?;
        let envs = [
            ("HOME", root.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", &root),
        ];
        let mut out = String::new();
        for args in [
            &[
                "remember",
                "sample: drain on SIGTERM",
                "--type",
                "playbook",
                "--topic",
                "launchd",
                "--name",
                "Drain a daemon",
            ][..],
            &[
                "remember",
                "sample: bootout before bootstrap",
                "--topic",
                "launchd",
            ],
            &["remember", "x", "--type", "knowledge"],
            &["remember", "x", "--topic", "Launch_D"],
            &["remember", "x", "--type", "playbook", "--topic", "-launchd"],
        ] {
            out.push_str(&ran(command(&envs, args).current_dir(&work), "")?);
        }
        let refused = "2\nsandman remember: takes a non-empty \"<body>\" first and --type user|feedback|project|reference, or knowledge|playbook with --topic <slug>\n";
        same(
            &out,
            &format!(
                "0\nsandman show traces/@launchd/playbook_drain_a_daemon.md\n0\nsandman show traces/@launchd/knowledge_sample_bootout_before_bootstrap.md\n{}",
                refused.repeat(3)
            ),
        )?;
        let remembered = read(&format!(
            "{root}/traces/@launchd/playbook_drain_a_daemon.md"
        ));
        let now = remembered
            .lines()
            .find_map(|said| said.strip_prefix("created: "))
            .unwrap_or_default();
        same(
            &masked(&remembered.replace(now, "<now>")),
            "---\nid: <id>\nname: Drain a daemon\ndescription: sample: drain on SIGTERM\ntype: playbook\ncreated: <now>\ntopic: launchd\norigin: hand\nsource: remember <now> \u{b7} -\n---\n\nsample: drain on SIGTERM\n",
        )?;
        // recall: the pages and their traces under the topic's label, no repository's bonus
        let path = stub(&root)?;
        fs::write(
            format!("{root}/answers"),
            r#"{"answers":{"0":{"noul":0.9},"1":{"noul":0.8},"2":{"noul":0.7},"3":{"noul":0.6}},"usage":{"input_tokens":1}}"#,
        )?;
        let recalled = sandman(
            &[&envs[..], &[("PATH", path.as_str())]].concat(),
            &[
                "recall",
                "--cue",
                "swap the launchd daemon",
                "--about",
                &work,
            ],
            "",
        )?;
        same(
            recalled
                .split_once("recall: scorer")
                .map_or("", |pair| pair.0),
            "0\nrecall \u{b7} swap the launchd daemon \u{b7} 4 of 4 \u{b7} pplx\n.90 Swap a launchd daemon (playbook \u{b7} knowledge/launchd/playbook_swap_a_launchd_daemon.md) \u{2014} launchd: swap a running daemon with kickstart -k\n.80 Launchd ExitTimeOut (knowledge \u{b7} knowledge/launchd/knowledge_launchd_exittimeout.md) \u{2014} launchd: a job past ExitTimeOut is killed\n.70 ~Drain a daemon (playbook \u{b7} traces/@launchd/playbook_drain_a_daemon.md) \u{2014} sample: drain on SIGTERM\n.60 ~sample: bootout before bootstrap (knowledge \u{b7} traces/@launchd/knowledge_sample_bootout_before_bootstrap.md) \u{2014} sample: bootout before bootstrap\nread one in full: sandman show <path>\n",
        )?;
        same(
            &read(&format!("{root}/pplx.in"))
                .contains(
                    "\"instructions\":\"Memory (knowledge \u{b7} launchd): Swap a launchd daemon",
                )
                .to_string(),
            "true",
        )?;
        same(
            &sandman(
                &envs,
                &[
                    "show",
                    "knowledge/launchd/playbook_swap_a_launchd_daemon.md",
                ],
                "",
            )?
            .replace(&updated, "<updated>"),
            "0\nSwap a launchd daemon (playbook) \u{b7} <updated>\nWhen: sample.\n\nSteps:\n1. sample: kickstart -k\n\nWatch for: sample: bootout raced KeepAlive (2026-11-10).\n",
        )?;
        let chart: Value =
            serde_json::from_str(sandman(&envs, &["chart"], "")?.get(2..).unwrap_or_default())?;
        same(
            &chart["knowledge"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|listed| {
                    format!(
                        "{} {} {} {}",
                        listed["topic"], listed["file"], listed["type"], listed["source"]
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
            "\"launchd\" \"knowledge_launchd_exittimeout.md\" \"knowledge\" \"consolidate\"\n\"launchd\" \"playbook_swap_a_launchd_daemon.md\" \"playbook\" \"consolidate\"",
        )
    }

    /// The weekly review. With too little evidence it never runs; then, one review an idle tick: a
    /// failed run, a reply of the wrong shape, an oversize guidance, nothing proposed, a proposal
    /// the replay judges worse and one whose judge gives no verdict leave `prompts/` alone; one
    /// judged no worse is adopted for both jobs, the defaults kept under `prompts/.history/`; a
    /// stop mid-run writes no line. The reflector reads the guidance in force and the evidence since
    /// the start, the consolidator a past bank rebuilt from `.pruned/`; the next encode runs on the
    /// adopted guidance, and no review is due again within the week.
    #[test]
    fn reflect() -> Outcome {
        let root = temp("reflect")?;
        let note = |name: &str, extra: &str, body: &str| {
            format!(
                "---\nname: {name}\ndescription: sample: {name}\ntype: feedback\n{extra}---\n\n{body}\n"
            )
        };
        let born = |at: &str, letter: &str| format!("created: {at}\nsession: @{letter}\n");
        let runs = [
            json!({"at": "2026-11-09T08:01:00Z", "kind": "encode", "machine": "studio", "outcome": "encoded", "session": "@a", "traces": 0u8}),
            json!({"at": "2026-11-09T08:02:00Z", "kind": "encode", "machine": "studio", "outcome": "encoded", "session": "@b", "traces": 0u8}),
            json!({"at": "2026-11-09T08:03:00Z", "bank": "-sample", "kept": 1u8, "kind": "consolidate", "machine": "studio", "merged": 1u8, "outcome": "consolidated", "pruned": 0u8}),
            json!({"at": "2026-11-09T08:04:00Z", "error": "sample: broke", "kind": "encode", "machine": "studio", "outcome": "failed", "session": "@c", "traces": 0u8}),
        ];
        let sent = |letter: &str, files: &[&str]| json!({"at": "2026-11-09T09:00:00Z", "kind": "recall", "machine": "studio", "sent": files.iter().map(|file| json!({"file": file, "score": 1u8})).collect::<Vec<_>>(), "session": format!("@{letter}")});
        let mut ledger: Vec<Value> = ["a", "b", "d"]
            .iter()
            .flat_map(|letter| {
                [
                    json!({"at": "2026-11-09T08:00:00Z", "interactive": *letter != "d", "kind": "start", "machine": "studio", "session": format!("@{letter}")}),
                    json!({"archived": format!("{root}/archive/{letter}.jsonl"), "at": "2026-11-09T08:00:30Z", "kind": "end", "machine": "studio", "outcome": "taken", "session": format!("@{letter}")}),
                ]
            })
            .collect();
        ledger.extend(runs.clone());
        ledger.extend([
            json!({"at": "2026-11-09T08:05:00Z", "kind": "encode", "machine": "laptop", "outcome": "encoded", "session": "@f", "traces": 0u8}),
            json!({"at": "2026-11-09T09:00:00Z", "file": "traces/-sample/feedback_t.md", "kind": "remember", "machine": "studio", "session": "@a", "type": "feedback"}),
            sent("a", &["-sample/x.md", "-sample/y.md"]),
            sent("b", &["-sample/x.md", "-sample/y.md"]),
            sent("c", &["-sample/x.md", "-sample/y.md", "-sample/z.md"]),
            json!({"at": "2026-11-09T09:01:00Z", "file": "-sample/y.md", "kind": "show", "machine": "studio", "session": "@b"}),
        ]);
        let day = |date: &str, file: &str| format!(".pruned/2026/11/{date}/120000--sample-{file}");
        let merge = |trace: &str| {
            format!(
                r#"{{"op":"merge","trace":"{trace}","memory":"project_m.md","description":"sample: merged","body":"sample: body"}}"#
            )
        };
        let files = [
            ("archive/a.jsonl".to_owned(), json!({"type": "user", "message": {"content": "case a"}}).to_string()),
            ("ledger/2026/11/09.jsonl".to_owned(), ledger.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")),
            (day("01", "ops.json"), format!(r#"{{"ops":[{},{{"op":"prune","trace":"feedback_u.md","reason":"sample: the session's story"}}]}}"#, merge("feedback_t.md"))),
            (day("01", "feedback_t.md"), note("T", &format!("{}source: remember 2026-11-01T11:00:00Z \u{b7} @a\n", born("2026-11-01T11:00:00Z", "a")), "sample: t")),
            (day("01", "feedback_u.md"), note("U", &born("2026-11-01T11:00:00Z", "a"), "sample: u")),
            (day("01", "project_m.md"), note("M", "", "sample: m first")),
            (day("02", "ops.json"), format!(r#"{{"ops":[{},{{"op":"keep","trace":"feedback_w.md","type":"project","name":"Sample: kept","description":"sample: kept","body":"sample: kept"}}]}}"#, merge("feedback_v.md"))),
            (day("02", "feedback_v.md"), note("V", &born("2026-11-02T10:00:00Z", "a"), "sample: v")),
            (day("02", "feedback_w.md"), note("W", &born("2026-11-02T11:00:00Z", "b"), "sample: w")),
            (day("02", "project_m.md"), note("M", "", "sample: m second")),
            ("memories/-sample/project_m.md".to_owned(), note("M", "", "sample: m now")),
            ("memories/-sample/project_sample_kept.md".to_owned(), note("Sample: kept", &born("2026-11-02T11:00:00Z", "b"), "sample: kept")),
            ("memories/-sample/user_other.md".to_owned(), note("Other", "", "sample: other")),
            ("reflector.sh.cases".to_owned(), "exit\nshape\nbig\nnone\nworse\nverdict\nadopt\nslow\n".to_owned()),
            ("reflector.sh".to_owned(), r#"cat > "$0.stdin"
if grep -qx '# b' "$0.stdin"; then
  a=$(sed -n '/^# a$/{n;p;}' "$0.stdin")
  case $(cat "$0.case") in
    worse) case $a in *old*) echo '{"better":"a"}';; *) echo '{"better":"b"}';; esac;;
    verdict) echo '{"better":"c"}';;
    adopt) if grep -qx '# bank' "$0.stdin"; then echo '{"better":"same"}'
      else case $a in *new*) echo '{"better":"a"}';; *) echo '{"better":"b"}';; esac; fi;;
  esac
  exit
fi
c=$(head -n 1 "$0.cases"); tail -n +2 "$0.cases" > "$0.rest"; mv "$0.rest" "$0.cases"; echo "$c" > "$0.case"
case $c in
  exit) cp "$0.stdin" "$0.first"; echo 'sample: broke' >&2; exit 3;;
  shape) echo '{"encode":1,"consolidate":null,"reason":"x"}';;
  big) echo '{"encode":"'$(printf '%0101d' 0)'","consolidate":null,"reason":"x"}';;
  none) echo '{"encode":null,"consolidate":null,"reason":"sample: nothing repeats"}';;
  worse) echo '{"encode":"sample: new worse","consolidate":null,"reason":"sample: worse"}';;
  verdict) echo '{"encode":"sample: new verdict","consolidate":null,"reason":"x"}';;
  adopt) echo '{"encode":"sample: new encode","consolidate":"sample: new consolidate","reason":"sample: both"}';;
  slow) echo $$ > "$0.pid"; exec sleep 30;;
esac
"#.to_owned()),
            ("encoder.sh".to_owned(), r#"g=$(head -n 1); echo "$g" >> "$0.log"
case $g in 'sample: new'*) u=new;; *) u=old;; esac
printf '{"traces":[],"under":"%s"}\n' $u
"#.to_owned()),
            ("consolidator.sh".to_owned(), r#"cat > "$0.in"
case $(head -n 1 "$0.in") in 'sample: new'*) u=new;; *) u=old;; esac
printf '{"ops":[],"under":"%s"}\n' $u
"#.to_owned()),
        ];
        plant(
            &root,
            &files
                .iter()
                .map(|file| (file.0.as_str(), file.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let stub = |name: &str| format!("sh {root}/{name}.sh");
        let (encoder, consolidator, reflector) =
            (stub("encoder"), stub("consolidator"), stub("reflector"));
        let envs = [
            ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
            ("SANDMAN_ENCODER", encoder.as_str()),
            ("SANDMAN_GUIDANCE_BYTES", "100"),
            ("SANDMAN_REFLECT_REPLAY", "1"),
            ("SANDMAN_REFLECTOR", reflector.as_str()),
            ("SANDMAN_TICK_MS", "10"),
            // the ledger's day: by the clock, decay pruned the 11/02 keep from 12/19 on
            ("SANDMAN_TODAY", "2026-11-09"),
        ];
        let read = |path: &str| fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
        let today = format!("ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let stop = |mut daemon: Daemon| -> Outcome {
            same(
                &format!(
                    "{} {:?}",
                    kill("-TERM", &daemon.0.id().to_string())?,
                    daemon.0.wait()?.code()
                ),
                "true Some(0)",
            )
        };
        // due by the clock, short of evidence: the tick passes the headless episode and stops there
        let (first, _) = serve(&root, &[&envs[..], &[("SANDMAN_REFLECT_MS", "0")]].concat())?;
        until(|| read(&today).contains("skipped"))?;
        thread::sleep(Duration::from_millis(200));
        stop(first)?;
        same(
            &format!(
                "{} {}",
                read(&today).lines().count(),
                read("reflector.sh.case").is_empty()
            ),
            "1 true",
        )?;
        let (second, _) = serve(
            &root,
            &[
                &envs[..],
                &[("SANDMAN_REFLECT_MIN", "0"), ("SANDMAN_REFLECT_MS", "0")],
            ]
            .concat(),
        )?;
        until(|| !read("reflector.sh.pid").is_empty())?;
        stop(second)?;
        same(
            &kill("-0", read("reflector.sh.pid").trim())?.to_string(),
            "false",
        )?;
        let reviews = || -> Result<Vec<String>, Box<dyn Error>> {
            read(&today)
                .lines()
                .filter(|line| line.contains(r#""kind":"reflect""#))
                .map(|line| {
                    let mut entry: Value = serde_json::from_str(line)?;
                    entry["at"] = json!(entry["at"].as_str().map(str::len));
                    // the store's order and the ladder's counts are `weekly`'s
                    for key in ["order", "proposed", "pruned"] {
                        drop(entry.as_object_mut().and_then(|fields| fields.remove(key)));
                    }
                    for path in entry["history"]
                        .as_object_mut()
                        .into_iter()
                        .flat_map(|history| history.values_mut())
                    {
                        *path = format!(
                            "prompts/.history/<stamp>{}",
                            path.as_str()
                                .and_then(|held| held.get(34..))
                                .unwrap_or_default()
                        )
                        .into();
                    }
                    Ok(entry.to_string())
                })
                .collect()
        };
        let review =
            |rest: &str| format!(r#"{{"at":20,{rest}"kind":"reflect","machine":"studio","#);
        let failed = |error: &str| {
            format!(
                r#"{}"outcome":"failed"}}"#,
                review(&format!(r#""error":{},"history":{{}},"#, json!(error)))
            )
        };
        let kept = |reason: &str, replay: &str| {
            format!(
                r#"{}"outcome":"kept","reason":"{reason}","replay":{{{replay}}}}}"#,
                review(r#""history":{},"#)
            )
        };
        let want = [
            failed("exit status: 3: sample: broke"),
            failed(r#"output: not a proposal: {"consolidate":null,"encode":1,"reason":"x"}"#),
            failed("output: encode guidance over 100 bytes"),
            kept("sample: nothing repeats", ""),
            kept("sample: worse", r#""encode":{"new":0,"old":1,"same":0}"#),
            failed(r#"output: not a verdict: {"better":"c"}"#),
            format!(
                r#"{}"outcome":"adopted","reason":"sample: both","replay":{{"consolidate":{{"new":0,"old":0,"same":1}},"encode":{{"new":1,"old":0,"same":0}}}}}}"#,
                review(
                    r#""history":{"consolidate":"prompts/.history/<stamp>-consolidate.md","encode":"prompts/.history/<stamp>-encode.md"},"#
                )
            ),
        ];
        same(&reviews()?.join("\n"), &want.join("\n"))?;
        // what the reflector read first: the guidance in force, then the evidence since the start
        let [encode, consolidate] = ["encode", "consolidate"].map(|job| {
            [
                ("encode", include_str!("../src/prompts/encode.md")),
                ("consolidate", include_str!("../src/prompts/consolidate.md")),
            ]
            .iter()
            .find(|prompt| prompt.0 == job)
            .map_or("", |prompt| prompt.1)
        });
        let evidence = format!(
            "# runs\n{}\n# ops\n- -sample: {{\"description\":\"sample: merged\",\"memory\":\"project_m.md\",\"op\":\"merge\",\"trace\":\"feedback_t.md\"}}\n- -sample: {{\"op\":\"prune\",\"reason\":\"sample: the session's story\",\"trace\":\"feedback_u.md\"}}\n- -sample: {{\"description\":\"sample: merged\",\"memory\":\"project_m.md\",\"op\":\"merge\",\"trace\":\"feedback_v.md\"}}\n- -sample: {{\"description\":\"sample: kept\",\"name\":\"Sample: kept\",\"op\":\"keep\",\"trace\":\"feedback_w.md\",\"type\":\"project\"}}\n\n# merged again\n- -sample/project_m.md \u{b7} merged 2 times\n\n# remembered by hand\n- T \u{2014} sample: T (traces/-sample/feedback_t.md)\n\n# sent, never read\n- -sample/x.md \u{b7} sent 3 times, never shown\n\n",
            runs.iter()
                .map(|run| ["- ", &run.to_string(), "\n"].concat())
                .collect::<String>()
        );
        same(
            &read("reflector.sh.first"),
            &format!(
                "{}\n{}\n<guidance job=\"encode\">\n{}\n</guidance>\n<guidance job=\"consolidate\">\n{}\n</guidance>\n<question>\nDoes the agent need this memory to carry out the request correctly?\n</question>\n\n# since\nthe start\n\n{}",
                include_str!("../src/prompts/reflect.md"),
                include_str!("../src/prompts/reflect.contract.md"),
                encode.trim_end(),
                consolidate.trim_end(),
                evidence.replace('@', ID)
            ),
        )?;
        // the last consolidate replay, under the new guidance: the 11/02 run's traces and the
        // memory it merged as it stood, beside the bank's other memory; its keep, still on the
        // shelf, left out
        same(
            &read("memories/-sample/project_sample_kept.md"),
            &files[11].1.replace('@', ID),
        )?;
        same(
            &read("consolidator.sh.in"),
            &format!(
                "sample: new consolidate\n{}\n# bank\n-sample\n\n# traces\n<trace file=\"feedback_v.md\">\n{}</trace>\n<trace file=\"feedback_w.md\">\n{}</trace>\n\n# memories\n<memory file=\"project_m.md\">\n{}</memory>\n<memory file=\"user_other.md\">\n{}</memory>\n",
                include_str!("../src/prompts/consolidate.contract.md"),
                files[7].1.replace('@', ID),
                files[8].1.replace('@', ID),
                files[9].1,
                files[12].1
            ),
        )?;
        let mut history: Vec<String> =
            fs::read_dir(format!("{root}/prompts/.history/{}", date(&["+%Y/%m/%d"])?))?
                .map(|entry| fs::read_to_string(entry?.path()))
                .collect::<io::Result<_>>()?;
        history.sort();
        let mut defaults = [consolidate, encode].map(str::to_owned);
        defaults.sort();
        same(
            &format!(
                "{history:?} {} {}",
                read("prompts/encode.md"),
                read("prompts/consolidate.md")
            ),
            &format!("{defaults:?} sample: new encode sample: new consolidate"),
        )?;
        // the next episode encodes under the adopted guidance; the next review is a week off
        let grown = format!(
            "{}\n{}\n{}",
            read("ledger/2026/11/09.jsonl"),
            json!({"at": "2026-11-09T10:00:00Z", "interactive": true, "kind": "start", "machine": "studio", "session": format!("{ID}e")}),
            json!({"archived": format!("{root}/archive/a.jsonl"), "at": "2026-11-09T10:00:30Z", "kind": "end", "machine": "studio", "outcome": "taken", "session": format!("{ID}e")})
        );
        fs::write(format!("{root}/ledger/2026/11/09.jsonl"), grown)?;
        let (third, _) = serve(
            &root,
            &[&envs[..], &[("SANDMAN_REFLECT_MIN", "0")]].concat(),
        )?;
        until(|| read(&today).contains(&format!("{ID}e")))?;
        thread::sleep(Duration::from_millis(200));
        stop(third)?;
        let old = encode.lines().next().unwrap_or_default();
        same(
            &format!("{}\n{}", reviews()?.len(), read("encoder.sh.log")),
            &format!(
                "7\n{}\n",
                [
                    old,
                    "sample: new worse",
                    old,
                    "sample: new verdict",
                    old,
                    "sample: new encode",
                    "sample: new encode"
                ]
                .join("\n")
            ),
        )
    }

    /// An adoption whose job's next two model runs both fail is rolled back once: the earlier
    /// version restored from `prompts/.history/`, the failing one kept there beside it; a job
    /// whose next run held is left.
    #[test]
    fn revert() -> Outcome {
        let root = temp("revert")?;
        let lines = [
            json!({"at": "2026-11-01T00:00:00Z", "history": {"consolidate": "prompts/.history/c.md", "encode": "prompts/.history/e.md"}, "kind": "reflect", "machine": "studio", "outcome": "adopted"}),
            json!({"at": "2026-11-01T00:01:00Z", "bank": "-x", "kind": "consolidate", "machine": "studio", "outcome": "consolidated"}),
            json!({"at": "2026-11-01T00:02:00Z", "kind": "encode", "machine": "studio", "outcome": "skipped", "session": "@p"}),
            json!({"at": "2026-11-01T00:03:00Z", "kind": "encode", "machine": "studio", "outcome": "failed", "session": "@p"}),
            json!({"at": "2026-11-01T00:04:00Z", "kind": "encode", "machine": "studio", "outcome": "failed", "session": "@q"}),
        ];
        plant(
            &root,
            &[
                (
                    "ledger/2026/11/01.jsonl",
                    &lines
                        .iter()
                        .map(Value::to_string)
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                ("prompts/.history/e.md", "sample: earlier\n"),
                ("prompts/consolidate.md", "sample: consolidate\n"),
                ("prompts/encode.md", "sample: adopted\n"),
            ],
        )?;
        let (mut daemon, _) = serve(&root, &[("SANDMAN_TICK_MS", "10")])?;
        let read = |path: &str| fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
        let today = format!("ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        until(|| !read(&today).is_empty())?;
        thread::sleep(Duration::from_millis(200));
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let mut line: Value = serde_json::from_str(&read(&today))?;
        let kept = line["history"]["encode"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (line["at"], line["history"]["encode"]) = (
            json!(line["at"].as_str().map(str::len)),
            json!(
                kept.strip_prefix("prompts/.history/")
                    .and_then(|file| file.get(17..))
            ),
        );
        same(
            &format!(
                "{} {line} {}{}",
                read(&today).lines().count(),
                read(&kept),
                read("prompts/encode.md")
            ),
            "1 {\"at\":20,\"history\":{\"encode\":\"-encode.md\"},\"kind\":\"reflect\",\"machine\":\"studio\",\"outcome\":\"reverted\",\"reason\":\"its next two runs failed\"} sample: adopted\nsample: earlier\n",
        )
    }

    /// The weekly review's decay and ladder: each note under the floor pruned with no model run
    /// (one about the person, a pinned one, a judged one and a trace kept), even when the model
    /// then fails; `# standing` and `# relearned` list what may graduate, each valid proposal an
    /// intention due today (a rung-2 line that neither replaces one nor says why dropped); `done`
    /// on one ends its note into the artifact, `drop` keeps it off the list until its body changes.
    #[test]
    fn weekly() -> Outcome {
        let root = temp("weekly")?;
        let note = |id: &str, kind: &str, extra: &str| {
            format!(
                "---\nid: {id}\nname: Sample {id}\ndescription: sample: {id}\ntype: {kind}\n{extra}origin: import\n---\n\nsample: {id}\n"
            )
        };
        let (old, fresh) = (
            "created: 2026-06-01T00:00:00Z\n",
            "created: 2026-11-01T00:00:00Z\n",
        );
        let verdict = |id: &str, file: &str, letter: char, said: &str| json!({"at": "2026-11-10T00:00:00Z", "by": "agent", "cue": null, "file": file, "id": id, "kind": "rethink", "machine": "studio", "session": format!("@{letter}"), "verdict": said, "why": null});
        let merged = |trace: &str, letter: char| json!({"at": "2026-11-10T00:00:00Z", "from": [{"digest": "x", "id": trace, "path": format!("traces/-w/feedback_{trace}.md"), "sessions": [format!("@{letter}")]}, {"digest": "x", "id": "a00000000002", "path": "-w/feedback_b.md", "sessions": []}], "kind": "rewrite", "machine": "studio", "model": "opus", "op": "merge", "reason": null, "to": {"id": "a00000000002", "path": "-w/feedback_b.md"}});
        let mut lines: Vec<Value> = Vec::new();
        for (id, file) in [
            ("a00000000001", "-w/feedback_a.md"),
            ("a00000000003", "-w/feedback_c.md"),
            ("a00000000004", "-w/feedback_d.md"),
            ("a00000000005", "-w/feedback_e.md"),
        ] {
            lines.extend(
                "abcde"
                    .chars()
                    .map(|letter| verdict(id, file, letter, "used")),
            );
        }
        lines.extend([
            verdict("a00000000009", "-w/feedback_blamed.md", 'a', "wrong"),
            merged("b00000000001", 'f'),
            merged("b00000000002", 'g'),
            merged("b00000000003", 'h'),
        ]);
        let notes = [
            (
                "memories/-w/feedback_a.md",
                note("a00000000001", "feedback", fresh),
            ),
            (
                "memories/-w/feedback_b.md",
                note("a00000000002", "feedback", fresh),
            ),
            (
                "memories/-w/feedback_c.md",
                note("a00000000003", "feedback", fresh),
            ),
            (
                "memories/-w/feedback_d.md",
                note("a00000000004", "feedback", fresh),
            ),
            (
                "memories/-w/feedback_e.md",
                note("a00000000005", "feedback", fresh),
            ),
            (
                "memories/-w/feedback_old.md",
                note("a00000000006", "feedback", old),
            ),
            ("memories/-w/user_old.md", note("a00000000007", "user", old)),
            (
                "memories/-w/feedback_pinned.md",
                note("a00000000008", "feedback", &format!("{old}recall: pin\n")),
            ),
            (
                "memories/-w/feedback_blamed.md",
                note("a00000000009", "feedback", old),
            ),
            (
                "knowledge/k/knowledge_old.md",
                note("a0000000000a", "knowledge", old),
            ),
            (
                "traces/-w/feedback_trace.md",
                note("a0000000000b", "feedback", old),
            ),
        ];
        let reply = |propose: &Value| {
            json!({"consolidate": null, "encode": null, "propose": propose, "reason": "sample: ladder"}).to_string()
        };
        let bad = json!([{"artifact": "a", "line": "l", "note": "a00000000003", "replaces": null, "rung": 2u8, "why": "w"}]);
        let good = json!([
            {"artifact": format!("{root}/repo/AGENTS.md"), "line": "Sample: a, always.", "note": "a00000000001", "replaces": null, "rung": 2u8, "why": "sample: saves a recall a session"},
            {"artifact": format!("{root}/repo/AGENTS.md"), "line": "Sample: d.", "note": "a00000000004", "replaces": "Sample: the old d.", "rung": 2u8, "why": ""},
            {"artifact": format!("{root}/repo/AGENTS.md"), "line": "Sample: e.", "note": "a00000000005", "replaces": null, "rung": 2u8, "why": " "},
            {"artifact": "~/repo/hk.pkl", "line": "Sample: a gate for b.", "note": "a00000000002", "replaces": null, "rung": 3u8, "why": "sample: relearned"},
        ]);
        // each input written beside, then renamed: the stop of `review` cuts the next run short
        // anywhere, and the last whole input is what the test reads
        let script = format!(
            "c=$(head -n 1 \"$0.cases\"); tail -n +2 \"$0.cases\" > \"$0.rest\"; mv \"$0.rest\" \"$0.cases\"\ncat > \"$0.new\"; mv \"$0.new\" \"$0.${{c:-none}}\"\ncase $c in\n  bad) echo '{}';;\n  good) echo '{}';;\n  *) echo '{{\"encode\":null,\"consolidate\":null,\"reason\":\"sample: none\"}}';;\nesac\n",
            reply(&bad),
            reply(&good)
        );
        let ledger_text = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let mut files: Vec<(&str, &str)> =
            notes.iter().map(|pair| (pair.0, pair.1.as_str())).collect();
        files.extend([
            ("intentions/0c000003.md", "---\ndue: 2026-11-12\ncreated: 2026-11-12T00:00:00Z\ngraduate: a00000000003\nstate: dropped\nclosed: 2026-11-15T00:00:00Z\n---\n\nSample: declined\n"),
            ("ledger/2026/11/10.jsonl", ledger_text.as_str()),
            ("reflector.sh", script.as_str()),
            ("reflector.sh.cases", "bad\ngood\n"),
        ]);
        plant(&root, &files)?;
        let reflector = format!("sh {root}/reflector.sh");
        let envs = [
            ("HOME", root.as_str()),
            ("SANDMAN_REFLECT_MIN", "0"),
            ("SANDMAN_REFLECT_MS", "0"),
            ("SANDMAN_REFLECTOR", reflector.as_str()),
            ("SANDMAN_TICK_MS", "10"),
            ("SANDMAN_TODAY", "2026-11-18"),
        ];
        let read = |path: &str| fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
        let today = format!("ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let kinds = |kind: &str| -> Vec<Value> {
            read(&today)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["kind"] == kind)
                .collect()
        };
        // a run of the daemon until `count` reviews are written, then its drain
        let review = |count: usize| -> Outcome {
            let (mut daemon, _) = serve(&root, &envs)?;
            until(|| kinds("reflect").len() >= count)?;
            same(
                &format!(
                    "{} {:?}",
                    kill("-TERM", &daemon.0.id().to_string())?,
                    daemon.0.wait()?.code()
                ),
                "true Some(0)",
            )
        };
        review(3)?;
        let chars = |picked: &[usize]| -> usize {
            picked
                .iter()
                .map(|&at| notes[at].1.replace('@', ID).chars().count())
                .sum()
        };
        let all: Vec<usize> = (0..notes.len()).collect();
        let kept: Vec<usize> = all
            .iter()
            .copied()
            .filter(|at| ![5, 9].contains(at))
            .collect();
        let order = |before: &[usize], after: &[usize]| json!({"after": {"chars": chars(after), "notes": after.len()}, "before": {"chars": chars(before), "notes": before.len()}, "merges": 0u8});
        let mut reviews = kinds("reflect");
        reviews.truncate(3);
        for line in &mut reviews {
            drop(line.as_object_mut().map(|fields| fields.remove("at")));
        }
        let error = format!(
            "output: not a proposal: {}",
            serde_json::from_str::<Value>(&reply(&bad))?
                .to_string()
                .chars()
                .take(200)
                .collect::<String>()
        );
        same(
            &serde_json::to_string_pretty(&reviews)?,
            &serde_json::to_string_pretty(&json!([
                {"error": error, "history": {}, "kind": "reflect", "machine": "studio", "order": order(&all, &kept), "outcome": "failed", "pruned": 2u8},
                {"history": {}, "kind": "reflect", "machine": "studio", "order": order(&kept, &kept), "outcome": "kept", "proposed": 3u8, "pruned": 0u8, "reason": "sample: ladder", "replay": {}},
                {"history": {}, "kind": "reflect", "machine": "studio", "order": order(&kept, &kept), "outcome": "kept", "proposed": 0u8, "pruned": 0u8, "reason": "sample: none", "replay": {}},
            ]))?,
        )?;
        // decay's lines, and its copies under .pruned/
        let pruned: Vec<String> = kinds("rewrite")
            .iter()
            .map(|line| {
                format!(
                    "{} {} {} {}",
                    line["op"], line["from"][0]["path"], line["reason"], line["to"]
                )
            })
            .collect();
        same(
            &pruned.join("\n"),
            "\"prune\" \"-w/feedback_old.md\" \"decay: strength 0 under 0.1\" null\n\"prune\" \"knowledge/k/knowledge_old.md\" \"decay: strength 0 under 0.1\" null",
        )?;
        let stamp = date(&["+%Y/%m/%d"])?;
        let mut aside: Vec<String> = fs::read_dir(format!("{root}/.pruned/{stamp}"))?
            .map(|entry| {
                Ok(entry?
                    .file_name()
                    .to_string_lossy()
                    .get(7..)
                    .unwrap_or_default()
                    .to_owned())
            })
            .collect::<io::Result<_>>()?;
        aside.sort();
        same(&aside.join(" "), "-w-feedback_old.md @k-knowledge_old.md")?;
        // what the reviews read: the ladder last, the dropped one and the ones held open absent
        let listed = |id: &str, file: &str, how: &str, count: u8| {
            format!(
                "- {id} \u{b7} {file} \u{b7} Sample {id} \u{2014} sample: {id} \u{b7} {how} in {count} sessions\n"
            )
        };
        let standing = |ids: &[(&str, &str)]| -> String {
            ids.iter()
                .map(|pair| listed(pair.0, pair.1, "used", 5))
                .collect()
        };
        let relearned = listed("a00000000002", "-w/feedback_b.md", "relearned", 3);
        same(
            &read("reflector.sh.good"),
            &format!(
                "{}# standing\n{}\n# relearned\n{relearned}\n",
                read("reflector.sh.good")
                    .split("# standing\n")
                    .next()
                    .unwrap_or_default(),
                standing(&[
                    ("a00000000001", "-w/feedback_a.md"),
                    ("a00000000004", "-w/feedback_d.md"),
                    ("a00000000005", "-w/feedback_e.md")
                ])
            ),
        )?;
        // the proposals: three intentions due today, about the artifact's directory
        let mut held: Vec<(String, String)> = fs::read_dir(format!("{root}/intentions"))?
            .map(|entry| {
                let path = entry?.path();
                let body = fs::read_to_string(&path)?;
                let id = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let masked: String = body
                    .lines()
                    .map(|line| {
                        if line.starts_with("created: 2026-11-12") || !line.starts_with("created: ")
                        {
                            line
                        } else {
                            "created: <now>"
                        }
                    })
                    .map(|line| [line, "\n"].concat())
                    .collect();
                Ok((masked, id))
            })
            .collect::<io::Result<_>>()?;
        held.sort();
        let open = |id: &str, artifact: &str, line: &str, what: &str| {
            format!(
                "---\ndue: 2026-11-18\ncreated: <now>\nabout: {root}/repo\ngraduate: {id}\nartifact: {root}/repo/{artifact}\nline: {line}\nstate: open\n---\n\nDone once {root}/repo/{artifact} holds the line: {line}{what}\n"
            )
        };
        same(
            &held.iter().map(|pair| pair.0.as_str()).collect::<String>(),
            &[
                "---\ndue: 2026-11-12\ncreated: 2026-11-12T00:00:00Z\ngraduate: a00000000003\nstate: dropped\nclosed: 2026-11-15T00:00:00Z\n---\n\nSample: declined\n".to_owned(),
                open("a00000000001", "AGENTS.md", "Sample: a, always.", " \u{2014} graduates Sample a00000000001 (rung 2): sample: saves a recall a session"),
                open("a00000000002", "hk.pkl", "Sample: a gate for b.", " \u{2014} graduates Sample a00000000002 (rung 3): sample: relearned"),
                open("a00000000004", "AGENTS.md", "Sample: d.", ", replacing: Sample: the old d. \u{2014} graduates Sample a00000000004 (rung 2)"),
            ]
            .concat(),
        )?;
        same(
            &kinds("defer")
                .iter()
                .map(|line| format!("{} {} {}", line["due"], line["graduate"], line["session"]))
                .collect::<Vec<_>>()
                .join("\n"),
            "\"2026-11-18\" \"a00000000001\" null\n\"2026-11-18\" \"a00000000004\" null\n\"2026-11-18\" \"a00000000002\" null",
        )?;
        // done holds the artifact to the line first: missing, or without it (whitespace aside),
        // the proposal stays open and the note active
        let verbs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
            ("SANDMAN_TODAY", "2026-11-18"),
        ];
        let agents = format!("{root}/repo/AGENTS.md");
        let unmoved = || {
            format!(
                "{} {}",
                read(&format!("intentions/{}.md", held[1].1)).contains("state: open"),
                !read("memories/-w/feedback_a.md").is_empty()
            )
        };
        let missing = sandman(&verbs, &["done", &held[1].1], "")?;
        fs::create_dir_all(format!("{root}/repo"))?;
        fs::write(&agents, "# repo\n\n- Sample:   d.\n")?;
        same(
            &format!(
                "{missing}{}{}",
                sandman(&verbs, &["done", &held[1].1], "")?,
                unmoved()
            ),
            &format!(
                "1\nsandman done: {agents}: No such file or directory (os error 2)\n1\nsandman done: {agents} does not hold the line \"Sample: a, always.\"\ntrue true"
            ),
        )?;
        fs::write(
            &agents,
            "# repo\n\n- Sample:   d.\n- Sample: a,\n  always.\n",
        )?;
        // a failed move, or a line that cannot be written (the note moved back), leaves it open
        let ledger_day = format!("{root}/{today}");
        fs::set_permissions(&ledger_day, Permissions::from_mode(0o444))?;
        let unwritten = sandman(&verbs, &["done", &held[1].1], "")?;
        fs::set_permissions(&ledger_day, Permissions::from_mode(0o644))?;
        same(
            &format!("{unwritten}{}", unmoved()),
            "1\nsandman done: Permission denied (os error 13)\ntrue true",
        )?;
        let day = format!("{root}/.pruned/{stamp}");
        fs::set_permissions(&day, Permissions::from_mode(0o555))?;
        let refused = sandman(&verbs, &["done", &held[3].1], "")?;
        fs::set_permissions(&day, Permissions::from_mode(0o755))?;
        same(
            &format!(
                "{refused}{}",
                read(&format!("intentions/{}.md", held[3].1)).contains("state: open")
            ),
            "1\nsandman done: Permission denied (os error 13)\ntrue",
        )?;
        same(
            &format!(
                "{}{}{}",
                sandman(&verbs, &["done", &held[1].1], "")?,
                sandman(&verbs, &["drop", &held[2].1], "")?,
                read("memories/-w/feedback_a.md").is_empty()
            ),
            &format!(
                "0\n{} done\ngraduated: -w/feedback_a.md \u{2192} {root}/repo/AGENTS.md\n0\n{} dropped\ntrue",
                held[1].1, held[2].1
            ),
        )?;
        let graduated = kinds("rewrite").pop().unwrap_or_default();
        same(
            &format!(
                "{} {} {}",
                graduated["op"], graduated["from"][0]["id"], graduated["to"]
            ),
            &format!(
                "\"graduate\" \"a00000000001\" {}",
                json!({"artifact": format!("{root}/repo/AGENTS.md")})
            ),
        )?;
        same(
            &sandman(&verbs, &["check"], "")?,
            "0\ncheck: 8 notes, 0 held, 0 released: clean\n",
        )?;
        // dropped: off the list while its body stands; changed, listed again
        review(kinds("reflect").len() + 1)?;
        let last = read("reflector.sh.none");
        same(
            last.get(last.find("# standing\n").unwrap_or_default()..)
                .unwrap_or_default(),
            &format!(
                "# standing\n{}\n",
                standing(&[("a00000000005", "-w/feedback_e.md")])
            ),
        )?;
        let file = format!("{root}/memories/-w/feedback_b.md");
        fs::write(
            &file,
            fs::read_to_string(&file)?
                .replace(fresh, &format!("{fresh}updated: 2099-01-01T00:00:00Z\n")),
        )?;
        review(kinds("reflect").len() + 1)?;
        same(
            &read("reflector.sh.none")
                .ends_with(&format!("# relearned\n{relearned}\n"))
                .to_string(),
            "true",
        )
    }

    /// Release: `check --release` prints what would go and deletes nothing; the tick's job deletes
    /// nothing while `check` fails (saying so once a day, not once a tick), then releases each
    /// unheld transcript past the grace (its sidecar and pointer too, a release line each, at most
    /// `$SANDMAN_RELEASE_TICK` a tick) and sweeps `.pruned/` to depth 1. Held: a running session, a
    /// held one, one waiting for encode, one a note names (one without an id: anywhere in its
    /// text), one the earlier sandman has not dreamed, one inside the grace; a tree made by hand
    /// under `.archive/` is never touched. Invariant 7 then guards what went.
    #[test]
    fn release() -> Outcome {
        let root = temp("release")?;
        let now = date(&["+%Y-%m-%dT%H:%M:%SZ"])?;
        let archive = |clock: &str, letter: char| {
            format!(".archive/claude/2026/11/01/{clock}-projects--w-@{letter}.jsonl")
        };
        let lined = |at: &str, kind: &str, letter: char, rest: &str| {
            format!(
                r#"{{"at":"{at}",{rest}"kind":"{kind}","machine":"laptop","session":"@{letter}"}}"#
            )
        };
        let taken = |letter: char, clock: &str| {
            [
                lined(
                    "2026-11-01T07:00:00Z",
                    "start",
                    letter,
                    r#""interactive":true,"#,
                ),
                lined(
                    &format!(
                        "2026-11-01T{}:{}:{}Z",
                        clock.get(..2).unwrap_or_default(),
                        clock.get(2..4).unwrap_or_default(),
                        clock.get(4..).unwrap_or_default()
                    ),
                    "end",
                    letter,
                    &format!(
                        r#""archived":"{root}/{}","outcome":"taken","#,
                        archive(clock, letter)
                    ),
                ),
            ]
            .join("\n")
        };
        let encoded = |letter: char, at: &str| {
            lined(at, "encode", letter, r#""outcome":"encoded","traces":0,"#)
        };
        let rewrite = |at: &str, id: &str, sessions: &str, op: &str, to: &str| {
            format!(
                r#"{{"at":"{at}","from":[{{"digest":"x","id":"{id}","path":"-w/{id}.md","sessions":[{sessions}]}}],"kind":"rewrite","machine":"laptop","model":"opus","op":"{op}","reason":null,"to":{to}}}"#
            )
        };
        let into_n = r#"{"id":"a00000000002","path":"-w/feedback_n.md"}"#;
        let story = [
            taken('1', "080000"),
            encoded('1', "2026-11-01T08:05:00Z"),
            taken('2', "080100"),
            encoded('2', &now),
            taken('3', "080200"),
            encoded('3', "2026-11-01T08:03:00Z"),
            lined("2026-11-02T00:00:00Z", "start", '3', r#""interactive":true,"#),
            lined("2026-11-01T07:00:00Z", "start", '4', r#""interactive":true,"#),
            lined("2026-11-01T08:03:00Z", "end", '4', r#""job":"j","outcome":"held","#),
            taken('5', "080400"),
            taken('6', "080500"),
            encoded('6', "2026-11-01T08:05:30Z"),
            taken('7', "080600"),
            encoded('7', "2026-11-01T08:06:30Z"),
            taken('a', "080900"),
            encoded('a', "2026-11-01T08:09:30Z"),
            rewrite("2026-10-01T00:00:00Z", "a00000000005", "", "merge", r#"{"id":"a00000000003","path":"-w/feedback_p1.md"}"#),
            rewrite("2026-11-01T00:00:00Z", "a00000000003", "", "merge", into_n),
            rewrite("2026-11-01T00:00:00Z", "a00000000006", "", "prune", "null"),
            rewrite("2026-11-01T00:00:00Z", "a00000000008", "", "prune", "null"),
            rewrite(&now, "a00000000007", r#""@a""#, "prune", "null"),
            r#"{"at":"2099-01-01T00:00:00Z","history":{},"kind":"reflect","machine":"laptop","outcome":"kept"}"#.to_owned(),
        ]
        .join("\n");
        let copy = |id: &str| format!("---\nid: {id}\nname: Sample\n---\n\nsample\n");
        let bad = "---\nid: a00000000004\nname: Bad\norigin: import\nstrength: 1\n---\n\nsample\n";
        let unplaced = "---\nname: Unplaced\norigin: import\n---\n\nsample: from @7\n";
        let files: Vec<(String, String)> = vec![
            ("ledger/2026/11/01.jsonl".to_owned(), story),
            (archive("080000", '1'), "x".repeat(100)),
            (
                archive("080000", '1').replace(".jsonl", "-dir/sub.jsonl"),
                "y".repeat(10),
            ),
            (
                "memories/.recent/@1.json".to_owned(),
                r#"{"archived":"x","dreamed":"2026-11-01T09:00:00Z"}"#.to_owned(),
            ),
            (archive("080100", '2'), "x".repeat(10)),
            (archive("080200", '3'), "x".repeat(10)),
            (archive("080300", '4'), "x".repeat(10)),
            (archive("080400", '5'), "x".repeat(10)),
            (archive("080500", '6'), "x".repeat(10)),
            (archive("080600", '7'), "x".repeat(70)),
            (archive("080700", '8'), "x".repeat(10)),
            (
                "memories/.recent/@8.json".to_owned(),
                r#"{"archived":"x","title":"waiting for its dream"}"#.to_owned(),
            ),
            (archive("080800", '9'), "x".repeat(90)),
            (archive("080900", 'a'), "x".repeat(10)),
            (
                ".archive/pruned-1/claude/2026/11/01/081000-x-@b.jsonl".to_owned(),
                "x".to_owned(),
            ),
            ("memories/-w/feedback_bad.md".to_owned(), bad.to_owned()),
            (
                "memories/-w/feedback_n.md".to_owned(),
                "---\nid: a00000000002\nname: N\nfrom: a00000000003\n---\n\nsample\n".to_owned(),
            ),
            (
                "memories/-w/feedback_named.md".to_owned(),
                "---\nid: a00000000001\nname: Named\nsessions: @6\n---\n\nsample\n".to_owned(),
            ),
            (
                "memories/-w/feedback_unplaced.md".to_owned(),
                unplaced.to_owned(),
            ),
            (
                ".pruned/2026/10/01/120000--w-feedback_n.md".to_owned(),
                copy("a00000000002"),
            ),
            (
                ".pruned/2026/10/01/120000--w-feedback_p0.md".to_owned(),
                copy("a00000000005"),
            ),
            (
                ".pruned/2026/10/01/120000--w-ops.json".to_owned(),
                r#"{"ops":[]}"#.to_owned(),
            ),
            (
                ".pruned/2026/11/01/120000--w-feedback_n.md".to_owned(),
                copy("a00000000002"),
            ),
            (
                ".pruned/2026/11/01/120000--w-feedback_p1.md".to_owned(),
                copy("a00000000003"),
            ),
            (
                ".pruned/2026/11/01/120000--w-feedback_qnew.md".to_owned(),
                copy("a00000000007"),
            ),
            (
                ".pruned/2026/11/01/120000--w-feedback_qold.md".to_owned(),
                copy("a00000000006"),
            ),
            (
                ".pruned/2026/11/01/120000--w-legacy.md".to_owned(),
                "---\nname: Legacy\n---\n\nsample\n".to_owned(),
            ),
            (
                ".pruned/2026/11/01/130000--w-ops.json".to_owned(),
                r#"{"ops":[{"op":"prune","trace":"feedback_t.md"}]}"#.to_owned(),
            ),
            (
                ".pruned/2026/11/01/130000--w-feedback_t.md".to_owned(),
                copy("a00000000008"),
            ),
        ];
        plant(
            &root,
            &files
                .iter()
                .map(|pair| (pair.0.as_str(), pair.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        let at = |path: &str| PathBuf::from(&root).join(path.replace('@', ID));
        let verbs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_REFLECT_REPLAY", "1"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let size = |path: &str| fs::metadata(at(path)).map_or(0, |meta| meta.len());
        let swept = [
            ".pruned/2026/10/01/120000--w-feedback_n.md",
            ".pruned/2026/10/01/120000--w-feedback_p0.md",
            ".pruned/2026/10/01/120000--w-ops.json",
            ".pruned/2026/11/01/120000--w-feedback_qold.md",
        ];
        let violations = "-w/feedback_bad.md: 3: strength is counted, never stored\n-w/feedback_unplaced.md: 1: no id\n";
        let backlog = swept
            .map(|path| format!("{path}: 6: past depth 1 and its grace\n"))
            .concat();
        same(
            &sandman(&verbs, &["check"], "")?,
            &format!("1\n{violations}{backlog}"),
        )?;
        // the dry run: the two unheld past the grace (7 is held by a note without an id), the copies
        let row = |clock: &str, letter: char, bytes: u64| {
            format!(
                "{}: release \u{b7} {ID}{letter} \u{b7} {bytes} bytes\n",
                archive(clock, letter).replace('@', ID)
            )
        };
        let sweeps = swept
            .map(|path| format!("{path}: sweep \u{b7} {} bytes\n", size(path)))
            .concat();
        let copies: u64 = swept.iter().map(|path| size(path)).sum();
        same(
            &sandman(&verbs, &["check", "--release"], "")?,
            &format!(
                "1\n{violations}{}{}{sweeps}release: 2 transcripts, 4 copies, {} bytes; held back: 2 violations\n",
                row("080000", '1', 110),
                row("080800", '9', 90),
                200 + copies
            ),
        )?;
        let before = ledger(&root)?;
        // the job held back: one line however many ticks pass, nothing deleted
        let log = |name: &str| {
            fs::read_to_string(format!("{root}/run/serve.log"))
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains(&format!("\"event\":\"{name}\"")))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let envs = [
            ("SANDMAN_REFLECT_REPLAY", "1"),
            ("SANDMAN_RELEASE_TICK", "2"),
            ("SANDMAN_TICK_MS", "10"),
        ];
        let (mut daemon, _) = serve(&root, &envs)?;
        until(|| log("embed").len() >= 5)?;
        let held_back: Vec<String> = log("release")
            .iter()
            .map(|line| {
                serde_json::from_str::<Value>(line).map(|entry| entry["reason"].to_string())
            })
            .collect::<Result<_, _>>()?;
        same(
            &format!(
                "{held_back:?} {} {}",
                at(&archive("080000", '1')).exists(),
                ledger(&root)? == before
            ),
            r#"["\"check: 2 violations, nothing released\""] true true"#,
        )?;
        // fixed by hand, the id two ticks before the gate opens (a tick reads its plan and its
        // check apart), the gate by rename: the job releases and sweeps
        fs::write(
            at("memories/-w/feedback_unplaced.md"),
            unplaced.replace("---\nname", "---\nid: a00000000009\nname"),
        )?;
        let ticks = log("embed").len();
        until(|| log("embed").len() >= ticks + 2)?;
        fs::write(at("bad.md"), bad.replace("strength: 1\n", ""))?;
        fs::rename(at("bad.md"), at("memories/-w/feedback_bad.md"))?;
        // two a tick, so the four copies take two sweeps: the stop waits for the last of them
        until(|| log("release").len() >= 4 && swept.iter().all(|path| !at(path).exists()))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let gone: Vec<Value> = ledger(&root)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["op"] == "release")
            .map(|mut line| {
                let digest = line["from"][0]["digest"].as_str().map(str::len);
                line["from"][0]["digest"] = json!(digest);
                line
            })
            .collect();
        let freed = |clock: &str, letter: char, bytes: u64| json!({"at": "A", "from": [{"bytes": bytes, "digest": 64u8, "id": null, "path": archive(clock, letter).replace('@', ID), "sessions": [format!("{ID}{letter}")]}], "kind": "rewrite", "machine": "studio", "model": null, "op": "release", "reason": null, "to": null});
        same(
            &serde_json::to_string_pretty(&gone)?,
            &serde_json::to_string_pretty(&json!([
                freed("080000", '1', 110),
                freed("080600", '7', 70),
                freed("080800", '9', 90)
            ]))?,
        )?;
        let left = |paths: &[String]| {
            paths
                .iter()
                .map(|path| at(path).exists().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        same(
            &left(&[
                archive("080000", '1'),
                archive("080000", '1').replace(".jsonl", "-dir"),
                "memories/.recent/@1.json".to_owned(),
                archive("080600", '7'),
                archive("080800", '9'),
            ]),
            "false false false false false",
        )?;
        same(
            &left(&[
                archive("080100", '2'),
                archive("080200", '3'),
                archive("080300", '4'),
                archive("080400", '5'),
                archive("080500", '6'),
                archive("080700", '8'),
                archive("080900", 'a'),
                ".archive/pruned-1/claude/2026/11/01/081000-x-@b.jsonl".to_owned(),
            ]),
            "true true true true true true true true",
        )?;
        let pruned: Vec<String> = [
            ".pruned/2026/11/01/120000--w-feedback_n.md",
            ".pruned/2026/11/01/120000--w-feedback_p1.md",
            ".pruned/2026/11/01/120000--w-feedback_qnew.md",
            ".pruned/2026/11/01/120000--w-legacy.md",
            ".pruned/2026/11/01/130000--w-ops.json",
            ".pruned/2026/11/01/130000--w-feedback_t.md",
        ]
        .iter()
        .chain(&swept)
        .map(|path| (*path).to_owned())
        .collect();
        same(
            &left(&pruned),
            "true true true true true true false false false false",
        )?;
        same(
            &sandman(&verbs, &["check"], "")?,
            "0\ncheck: 4 notes, 5 held, 3 released: clean\n",
        )?;
        same(
            &sandman(&verbs, &["check", "--release"], "")?,
            "0\nrelease: 0 transcripts, 0 copies, 0 bytes\n",
        )?;
        // what went stays gone: a note naming it, or the transcript back on disk, breaks 7
        fs::write(
            at("memories/-w/feedback_back.md"),
            "---\nid: a0000000000a\nname: Back\nsessions: @1\n---\n\nsample\n".replace('@', ID),
        )?;
        fs::write(at(&archive("080800", '9')), "x")?;
        let today = fs::read_to_string(at(&format!("ledger/{}.jsonl", date(&["+%Y/%m/%d"])?)))?;
        let released_at = serde_json::from_str::<Value>(
            today
                .lines()
                .rfind(|line| line.contains(&format!("{ID}9")) && line.contains("release"))
                .unwrap_or_default(),
        )?["at"]
            .to_string();
        same(
            &sandman(&verbs, &["check"], "")?,
            &format!(
                "1\n-w/feedback_back.md: 7: names released {ID}1\n{}: 7: released {}, still on disk\n",
                archive("080800", '9').replace('@', ID),
                released_at.trim_matches('"')
            ),
        )
    }

    /// Release frees only what is provably done with: a session whose encode failed stays held; an
    /// id'd `.pruned/` copy no rewrite line ends and no note holds (a move whose line never landed)
    /// is never swept and holds the job back, named, until a person restores it; a tree made by
    /// hand under `.pruned/` and a symlinked day dir under either store are never walked.
    #[test]
    fn release_guards() -> Outcome {
        let root = temp("release-guards")?;
        let archived = |clock: &str, letter: char| {
            format!(".archive/claude/2026/11/01/{clock}-projects--w-@{letter}.jsonl")
        };
        let story = |letter: char, clock: &str, outcome: &str| {
            [
                format!(
                    r#"{{"at":"2026-11-01T07:00:00Z","interactive":true,"kind":"start","machine":"laptop","session":"@{letter}"}}"#
                ),
                format!(
                    r#"{{"archived":"{root}/{}","at":"2026-11-01T08:00:00Z","kind":"end","machine":"laptop","outcome":"taken","session":"@{letter}"}}"#,
                    archived(clock, letter)
                ),
                format!(
                    r#"{{"at":"2026-11-01T08:05:00Z","kind":"encode","machine":"laptop","outcome":"{outcome}","session":"@{letter}","traces":0}}"#
                ),
            ]
            .join("\n")
        };
        let pruned = |id: &str| {
            format!(
                r#"{{"at":"2026-10-01T00:00:00Z","from":[{{"digest":"x","id":"{id}","path":"-w/x.md","sessions":[]}}],"kind":"rewrite","machine":"laptop","model":"opus","op":"prune","reason":null,"to":null}}"#
            )
        };
        let lines = [
            story('1', "080000", "failed"),
            story('2', "080100", "encoded"),
            pruned("a00000000002"),
            pruned("a00000000003"),
            pruned("a00000000004"),
            r#"{"at":"2099-01-01T00:00:00Z","history":{},"kind":"reflect","machine":"laptop","outcome":"kept"}"#.to_owned(),
        ]
        .join("\n");
        let copy =
            |id: &str| format!("---\nid: {id}\nname: Sample\norigin: import\n---\n\nsample\n");
        let orphan = ".pruned/2026/10/01/120000--w-feedback_o.md";
        let files = [
            ("ledger/2026/11/01.jsonl".to_owned(), lines),
            (archived("080000", '1'), "x".repeat(10)),
            (archived("080100", '2'), "x".repeat(20)),
            (
                "outside/day/080000-projects--w-@3.jsonl".to_owned(),
                "x".to_owned(),
            ),
            (orphan.to_owned(), copy("a00000000001")),
            (
                ".pruned/2026/10/01/120000--w-feedback_p.md".to_owned(),
                copy("a00000000002"),
            ),
            (
                ".pruned/reconsolidate-2026-11-14/memories/-w/feedback_h.md".to_owned(),
                copy("a00000000003"),
            ),
            (
                "outside/pruned/120000--w-feedback_s.md".to_owned(),
                copy("a00000000004"),
            ),
        ];
        plant(
            &root,
            &files
                .iter()
                .map(|pair| (pair.0.as_str(), pair.1.as_str()))
                .collect::<Vec<_>>(),
        )?;
        symlink(
            format!("{root}/outside/day"),
            format!("{root}/.archive/claude/2026/11/02"),
        )?;
        symlink(
            format!("{root}/outside/pruned"),
            format!("{root}/.pruned/2026/10/02"),
        )?;
        let verbs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let swept = ".pruned/2026/10/01/120000--w-feedback_p.md";
        let named = format!(
            "{orphan}: 4: id a00000000001 is neither active nor ended: restore it or end it\n"
        );
        same(
            &format!(
                "{}{}",
                sandman(&verbs, &["check"], "")?,
                sandman(&verbs, &["check", "--release"], "")?
            ),
            &format!(
                "1\n{named}{swept}: 6: past depth 1 and its grace\n1\n{named}{}: release \u{b7} {ID}2 \u{b7} 20 bytes\n{swept}: sweep \u{b7} {} bytes\nrelease: 1 transcripts, 1 copies, {} bytes; held back: 1 violations\n",
                archived("080100", '2').replace('@', ID),
                copy("a00000000002").len(),
                20 + copy("a00000000002").len()
            ),
        )?;
        // restored by hand, the job runs: the failed encode's transcript stays, and so does every
        // file it was never to walk
        let at = |path: &str| PathBuf::from(&root).join(path.replace('@', ID));
        fs::create_dir_all(at("memories/-w"))?;
        fs::rename(at(orphan), at("memories/-w/feedback_o.md"))?;
        let (mut daemon, _) = serve(&root, &[("SANDMAN_TICK_MS", "10")])?;
        until(|| !at(&archived("080100", '2')).exists() && !at(swept).exists())?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        same(
            &[
                archived("080000", '1').as_str(),
                "outside/day/080000-projects--w-@3.jsonl",
                ".pruned/reconsolidate-2026-11-14/memories/-w/feedback_h.md",
                "outside/pruned/120000--w-feedback_s.md",
            ]
            .map(|path| at(path).exists().to_string())
            .join(" "),
            "true true true true",
        )?;
        same(
            &sandman(&verbs, &["check"], "")?,
            "0\ncheck: 1 notes, 1 held, 1 released: clean\n",
        )
    }

    /// A consolidate whose rewrite lines cannot be written puts its moves back and fails: the
    /// trace it pruned is where it was, no copy is left in `.pruned/`, and `check` stays clean.
    #[test]
    fn consolidate_unwritten() -> Outcome {
        let root = temp("consolidate-unwritten")?;
        let trace = "---\nid: a00000000001\nname: T\ndescription: t\ntype: feedback\ncreated: 2026-11-01T00:00:00Z\norigin: import\n---\n\nsample\n";
        let script = "f=\"$SANDMAN_ROOT/ledger/$(date -u +%Y/%m/%d).jsonl\"\nmkdir -p \"$(dirname \"$f\")\"\ntouch \"$f\"\nchmod 444 \"$f\"\necho '{\"ops\":[{\"op\":\"prune\",\"trace\":\"feedback_t.md\",\"reason\":\"r\"}]}'\n";
        plant(
            &root,
            &[
                ("traces/-w/feedback_t.md", trace),
                ("consolidator.sh", script),
            ],
        )?;
        let consolidator = format!("sh {root}/consolidator.sh");
        let (mut daemon, _) = serve(
            &root,
            &[
                ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        let log = || fs::read_to_string(format!("{root}/run/serve.log")).unwrap_or_default();
        until(|| log().contains(r#""event":"consolidate""#))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        fs::set_permissions(&today, Permissions::from_mode(0o644))?;
        let copies = fs::read_dir(format!("{root}/.pruned/{}", date(&["+%Y/%m/%d"])?))
            .map_or(0, Iterator::count);
        same(
            &format!(
                "{} {copies} {}",
                fs::read_to_string(format!("{root}/traces/-w/feedback_t.md"))? == trace,
                fs::read_to_string(&today)?.is_empty()
            ),
            "true 0 true",
        )?;
        same(
            &sandman(
                &[
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", root.as_str()),
                ],
                &["check"],
                "",
            )?,
            "0\ncheck: 1 notes, 0 held, 0 released: clean\n",
        )
    }

    /// An intention's id is its file stem: an `id:` in its frontmatter steers neither the match
    /// nor the path `done` writes it back to.
    #[test]
    fn intention_id() -> Outcome {
        let root = temp("intention-id")?;
        // up out of the root and back into it, so a path it steered lands where the test looks
        let steer = format!(
            "../../{}/x",
            PathBuf::from(&root)
                .file_name()
                .and_then(|base| base.to_str())
                .unwrap_or_default()
        );
        plant(
            &root,
            &[(
                "intentions/0a1b2c3d.md",
                &format!("---\nid: {steer}\ndue: 2026-11-03\nstate: open\n---\n\nSample\n"),
            )],
        )?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        same(
            &format!(
                "{}{}{} {}",
                sandman(&envs, &["done", &steer], "")?,
                sandman(&envs, &["done", "0a1b"], "")?,
                fs::read_to_string(format!("{root}/intentions/0a1b2c3d.md"))?
                    .contains("state: done"),
                PathBuf::from(&root).join("x.md").exists()
            ),
            &format!(
                "1\nsandman done: {steer} is not one intention's id (0 match)\n0\n0a1b2c3d done\ntrue false"
            ),
        )
    }

    /// `check --fix` never guesses at a frontmatter it cannot read (CRLF line endings, a fence
    /// never closed): the note is left whole and named, for a person.
    #[test]
    fn fix_garbled() -> Outcome {
        let root = temp("fix-garbled")?;
        let (crlf, open) = (
            "---\r\nname: Crlf\r\norigin: import\r\n---\r\n\r\nsample\r\n",
            "---\nname: Open\norigin: import\n\nsample\n",
        );
        plant(
            &root,
            &[
                ("memories/-w/feedback_crlf.md", crlf),
                ("memories/-w/feedback_open.md", open),
            ],
        )?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let named = |file: &str| {
            format!(
                "-w/feedback_{file}.md: 1: frontmatter unreadable (a CR, or no closing ---): fix it by hand\n-w/feedback_{file}.md: 1: no id\n-w/feedback_{file}.md: 2: no source\n"
            )
        };
        same(
            &format!(
                "{}{}",
                sandman(&envs, &["check", "--fix"], "")?,
                fs::read_to_string(format!("{root}/memories/-w/feedback_crlf.md"))? == crlf
                    && fs::read_to_string(format!("{root}/memories/-w/feedback_open.md"))? == open
            ),
            &format!("1\ncheck: fixed 0\n{}{}true", named("crlf"), named("open")),
        )
    }

    /// A memory judged stale is pruned though an example once found it useful: the pass that answers
    /// the verdict does not count the note's own examples, before or after, still counts the
    /// others', a judged one's of another bank among them, and scores both sides on the examples
    /// as it began, whatever a forget or a rethink writes meanwhile. The prune stands though it
    /// lowers the score (a note ranked under it moves into the top 5); a merge of notes and a prune
    /// no verdict names in the same pass are put back. A pass without an op writes its own line and
    /// no blank one.
    #[test]
    fn evaluation_judged() -> Outcome {
        let root = temp("evaluation-judged")?;
        let note = |id: &str, name: &str| {
            format!(
                "---\nid: {id}\nname: {name}\ndescription: sample\ntype: feedback\ncreated: 2026-11-10T00:00:00Z\norigin: import\n---\n\nsample\n"
            )
        };
        let example = |id: &str, path: &str, cue: &str, label: u8| {
            json!({"about": null, "at": "2026-11-10T00:00:00Z", "cue": cue, "digest": "x", "id": id, "label": label, "path": path, "session": null, "verdict": (["irrelevant", "used"][usize::from(label)])}).to_string()
        };
        let stale = |id: &str, file: &str| {
            json!({"at": "2026-11-11T00:00:00Z", "by": "agent", "file": file, "id": id, "kind": "rethink", "session": null, "verdict": "stale", "why": "sample"}).to_string()
        };
        plant(
            &root,
            &[
                (
                    "consolidator.sh",
                    // a forget drops the first example, a rethink adds one of the judged note
                    r#"cat > "$0.in"; f=${0%/*}/eval/recall.jsonl
if ! grep -q feedback_proxy.md "$0.in"; then echo '{"ops":[]}'; exit; fi
{ tail -n +2 "$f"; grep proxy "$f"; } > "$f.new"; mv "$f.new" "$f"
echo '{"ops":[{"op":"prune","memory":"feedback_proxy.md","reason":"sample: the proxy is gone"},{"op":"prune","memory":"feedback_three.md","reason":"sample: no verdict names it"},{"op":"merge","memories":["feedback_one.md","feedback_two.md"],"type":"feedback","name":"Sample merged","description":"sample","body":"sample"}]}'"#,
                ),
                (
                    "eval/recall.jsonl",
                    &[
                        example("e00000000002", "-e/feedback_clock.md", "inject a clock", 1),
                        example(
                            "e00000000001",
                            "-e/feedback_proxy.md",
                            "restore the proxy",
                            1,
                        ),
                        // never met: the clock's words are not these
                        example("e00000000002", "-e/feedback_clock.md", "bake sourdough", 1),
                        example("f00000000001", "-f/feedback_vpn.md", "deploy over vpn", 1),
                        // met while the proxy's note and four more rank above it
                        example("a00000000005", "-g/feedback_5.md", "relay", 0),
                    ]
                    .map(|line| format!("{line}\n"))
                    .concat(),
                ),
                (
                    "ledger/2026/11/11.jsonl",
                    &[
                        stale("e00000000001", "-e/feedback_proxy.md"),
                        stale("f00000000001", "-f/feedback_vpn.md"),
                    ]
                    .join("\n"),
                ),
                (
                    "memories/-e/feedback_clock.md",
                    &note("e00000000002", "Pass a clock in"),
                ),
                (
                    "memories/-e/feedback_proxy.md",
                    &note("e00000000001", "Restore the proxy: relay, relay, relay"),
                ),
                ("memories/-e/feedback_one.md", &note("e00000000003", "One")),
                (
                    "memories/-e/feedback_three.md",
                    &note("e00000000005", "Three"),
                ),
                ("memories/-e/feedback_two.md", &note("e00000000004", "Two")),
                (
                    "memories/-f/feedback_vpn.md",
                    &note("f00000000001", "Deploy over vpn"),
                ),
            ],
        )?;
        for nth in 1..=5u8 {
            plant(
                &root,
                &[(
                    &format!("memories/-g/feedback_{nth}.md"),
                    &note(&format!("a0000000000{nth}"), "Relay"),
                )],
            )?;
        }
        let consolidator = format!("sh {root}/consolidator.sh");
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let written = || fs::read_to_string(&today).unwrap_or_default();
        let passes = |bank: &str| -> Vec<Value> {
            written()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["kind"] == "consolidate" && line["bank"] == bank)
                .collect()
        };
        let (mut daemon, _) = serve(
            &root,
            &[
                ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
                ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
                ("SANDMAN_TICK_MS", "10"),
            ],
        )?;
        until(|| !passes("-e").is_empty() && !passes("-f").is_empty())?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let pass = passes("-e").pop().unwrap_or_default();
        let order = &pass["order"];
        let held = |file: &str| fs::exists(format!("{root}/memories/-e/feedback_{file}.md"));
        same(
            &format!(
                "{} {} {} proxy {} three {} one {} merged {} blank {}",
                pass["outcome"],
                order["before"]["eval"],
                order["after"]["eval"],
                held("proxy")?,
                held("three")?,
                held("one")?,
                held("sample_merged")?,
                written().lines().any(str::is_empty)
            ),
            "\"reverted\" 0.75 0.5 proxy false three true one true merged false blank false",
        )
    }

    /// The recall evaluation: each order block carries `eval`, the share of `eval/recall.jsonl`'s
    /// examples recall's lexical rank gets right. A consolidate whose merge of notes lowers it is
    /// reverted (the merge's note removed, its parents put back, `revert` lines, the intake kept);
    /// one that lowers notes and keeps the score stands. A decay retirement that lowers it is put
    /// back on its own, the harmless ones standing, before the review's model run. A selection question the review proposes is scored with the one in
    /// force over the examples by the decision model, adopted when no worse, and recall asks it;
    /// a scorer that answers nothing fails the review.
    #[test]
    fn evaluation() -> Outcome {
        let root = temp("evaluation")?;
        let note = |id: &str, name: &str, description: &str, extra: &str| {
            format!(
                "---\nid: {id}\nname: {name}\ndescription: {description}\ntype: feedback\ncreated: 2026-11-10T00:00:00Z\n{extra}origin: import\n---\n\nsample: {name}\n"
            )
        };
        let example = |id: &str, path: &str, cue: &str, label: u8| {
            json!({"about": null, "at": "2026-11-10T00:00:00Z", "cue": cue, "digest": "x", "id": id, "label": label, "path": path, "session": format!("{ID}a"), "verdict": (["irrelevant", "used"][usize::from(label)])}).to_string()
        };
        let keep = |trace: &str| {
            format!(
                r#"{{"op":"keep","trace":"{trace}","type":"feedback","name":"Sample kept {trace}","description":"sample","body":"sample"}}"#
            )
        };
        let script = format!(
            "cat > \"$0.in\"\nc=$(head -n 1 \"$0.cases\"); tail -n +2 \"$0.cases\" > \"$0.rest\"; mv \"$0.rest\" \"$0.cases\"\ncase $c in\n  merge) echo '{{\"ops\":[{},{{\"op\":\"merge\",\"memories\":[\"feedback_clock.md\",\"feedback_wall.md\"],\"type\":\"feedback\",\"name\":\"Sample merged\",\"description\":\"sample\",\"body\":\"sample\"}}]}}';;\n  prune) echo '{{\"ops\":[{},{{\"op\":\"prune\",\"memory\":\"feedback_wall.md\",\"reason\":\"sample: superseded\"}}]}}';;\nesac\n",
            keep("feedback_new.md"),
            keep("feedback_more.md")
        );
        let clock = note(
            "e00000000001",
            "Pass a clock in",
            "tests take an injected clock",
            "",
        );
        let wall = note(
            "e00000000002",
            "Wall time in logs",
            "logs print the wall clock",
            "",
        );
        plant(
            &root,
            &[
                ("consolidator.sh", &script),
                ("consolidator.sh.cases", "merge\nprune\n"),
                (
                    "eval/recall.jsonl",
                    &example("e00000000001", "-e/feedback_clock.md", "inject a clock", 1),
                ),
                ("memories/-e/feedback_clock.md", &clock),
                ("memories/-e/feedback_wall.md", &wall),
                (
                    "traces/-e/feedback_new.md",
                    &note("e00000000003", "New", "sample", ""),
                ),
            ],
        )?;
        let consolidator = format!("sh {root}/consolidator.sh");
        let envs = [
            ("SANDMAN_CONSOLIDATE_QUIET_MS", "0"),
            ("SANDMAN_CONSOLIDATOR", consolidator.as_str()),
            ("SANDMAN_TICK_MS", "10"),
        ];
        let read = |path: &str| fs::read_to_string(format!("{root}/{path}")).unwrap_or_default();
        let today = format!("ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        let kinds = |kind: &str| -> Vec<Value> {
            read(&today)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["kind"] == kind)
                .map(|mut line| {
                    drop(line.as_object_mut().map(|fields| fields.remove("at")));
                    line
                })
                .collect()
        };
        let stop = |mut daemon: Daemon| -> Outcome {
            same(
                &format!(
                    "{} {:?}",
                    kill("-TERM", &daemon.0.id().to_string())?,
                    daemon.0.wait()?.code()
                ),
                "true Some(0)",
            )
        };
        // an order block without its characters, which `fewer` compares
        let order = |line: &Value| {
            let mut block = line["order"].clone();
            for side in ["after", "before"] {
                drop(
                    block[side]
                        .as_object_mut()
                        .map(|fields| fields.remove("chars")),
                );
            }
            block
        };
        let fewer = |line: &Value| {
            line["order"]["after"]["chars"].as_u64() < line["order"]["before"]["chars"].as_u64()
        };
        // the merge loses the example's words: reverted, the keep stands
        let (first, _) = serve(&root, &envs)?;
        until(|| kinds("consolidate").len() == 1)?;
        stop(first)?;
        let pass = kinds("consolidate").pop().unwrap_or_default();
        same(
            &format!("{} {} {}", pass["outcome"], order(&pass), fewer(&pass)),
            &format!(
                "\"reverted\" {} true",
                json!({"after": {"eval": 0.0f64, "notes": 2u8}, "before": {"eval": 1.0f64, "notes": 3u8}, "merges": 1u8})
            ),
        )?;
        let lines: Vec<String> = kinds("rewrite")
            .iter()
            .map(|line| {
                let from: Vec<String> = line["from"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|entry| entry["path"].as_str().unwrap_or_default().to_owned())
                    .collect();
                format!(
                    "{} {from:?} {} {}",
                    line["op"], line["to"]["path"], line["reason"]
                )
            })
            .collect();
        let cause = "\"order: eval 1.0 \u{2192} 0.0\"";
        same(
            &lines.join("\n"),
            &[
                "\"keep\" [\"traces/-e/feedback_new.md\"] \"-e/feedback_sample_kept_feedback_new_md.md\" null".to_owned(),
                "\"merge\" [\"-e/feedback_clock.md\", \"-e/feedback_wall.md\"] \"-e/feedback_sample_merged.md\" null".to_owned(),
                format!("\"revert\" [\"-e/feedback_sample_merged.md\"] null {cause}"),
                format!("\"revert\" [] \"-e/feedback_clock.md\" {cause}"),
                format!("\"revert\" [] \"-e/feedback_wall.md\" {cause}"),
            ]
            .join("\n"),
        )?;
        same(
            &format!(
                "{} {} {}",
                read("memories/-e/feedback_clock.md") == clock,
                read("memories/-e/feedback_wall.md") == wall,
                read("memories/-e/feedback_sample_merged.md").is_empty()
            ),
            "true true true",
        )?;
        let verbs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        same(
            &sandman(&verbs, &["check"], "")?,
            "0\ncheck: 3 notes, 0 held, 0 released: clean\n",
        )?;
        // a prune that keeps the score lowers the notes: it stands
        plant(
            &root,
            &[(
                "traces/-e/feedback_more.md",
                &note("e00000000004", "More", "sample", ""),
            )],
        )?;
        let (second, _) = serve(&root, &envs)?;
        until(|| kinds("consolidate").len() == 2)?;
        stop(second)?;
        let stood = kinds("consolidate").pop().unwrap_or_default();
        same(
            &format!("{} {}", stood["outcome"], order(&stood)),
            &format!(
                "\"consolidated\" {}",
                json!({"after": {"eval": 1.0f64, "notes": 3u8}, "before": {"eval": 1.0f64, "notes": 4u8}, "merges": 0u8})
            ),
        )?;
        same(
            &sandman(&verbs, &["check"], "")?,
            "0\ncheck: 3 notes, 0 held, 0 released: clean\n",
        )?;
        // the weekly review: a retirement that loses an example is put back; a question no worse is
        // adopted, a worse one kept out, a scorer's silence fails the review
        let weekly = temp("evaluation-weekly")?;
        let vpn = note(
            "f00000000001",
            "Deploy needs the vpn",
            "the deploy host is private",
            "",
        )
        .replace("2026-11-10", "2026-06-01");
        let dull = note("f00000000003", "Dull", "nothing", "").replace("2026-11-10", "2026-06-01");
        let reflector = r#"c=$(head -n 1 "$0.cases"); tail -n +2 "$0.cases" > "$0.rest"; mv "$0.rest" "$0.cases"
cat > "$0.$c"
case $c in '') q=null;; *) q="\"sample: $c question?\"";; esac
printf '{"encode":null,"consolidate":null,"question":%s,"reason":"sample"}\n' "$q"
"#;
        plant(
            &weekly,
            &[
                (
                    "answers",
                    r#"{"answers":{"0":{"noul":0.1}},"usage":{"input_tokens":3}}"#,
                ),
                (
                    "eval/recall.jsonl",
                    &[
                        example(
                            "f00000000001",
                            "-q/feedback_vpn.md",
                            "deploy behind the vpn",
                            1,
                        ),
                        example(
                            "f00000000002",
                            "-q/feedback_notes.md",
                            "deploy behind the vpn",
                            0,
                        )
                        .replace("\"about\":null", "\"about\":\"elsewhere\""),
                    ]
                    .join("\n"),
                ),
                (
                    "memories/-q/feedback_notes.md",
                    &note("f00000000002", "Beta release notes", "cut weekly", ""),
                ),
                ("memories/-q/feedback_dull.md", &dull),
                ("memories/-q/feedback_vpn.md", &vpn),
                (
                    "pplx.fail",
                    "case \"$body\" in *failing*) exit 22;; *worse*) echo '{\"answers\":{\"0\":{\"noul\":0.1}}}'; exit;; *Deploy*) echo '{\"answers\":{\"0\":{\"noul\":0.9}}}'; exit;; esac\n",
                ),
                ("reflector.sh", reflector),
                ("reflector.sh.cases", "better\nworse\nfailing\n"),
            ],
        )?;
        let path = stub(&weekly)?;
        let reflecting = format!("sh {weekly}/reflector.sh");
        let (third, _) = serve(
            &weekly,
            &[
                ("PATH", path.as_str()),
                ("SANDMAN_REFLECT_MIN", "0"),
                ("SANDMAN_REFLECT_MS", "0"),
                ("SANDMAN_REFLECTOR", reflecting.as_str()),
                ("SANDMAN_SCORERS", "pplx"),
                ("SANDMAN_TICK_MS", "10"),
                ("SANDMAN_TODAY", "2026-11-18"),
            ],
        )?;
        let reviews = || -> Vec<Value> {
            fs::read_to_string(format!("{weekly}/{today}"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|line| line["kind"] == "reflect")
                .collect()
        };
        until(|| reviews().len() >= 3)?;
        stop(third)?;
        let seen: Vec<String> = reviews()
            .iter()
            .take(3)
            .map(|line| {
                format!(
                    "{} {} {} {} {} {}",
                    line["outcome"],
                    line["pruned"],
                    line["reverted"],
                    line["replay"]["question"],
                    line["history"].as_object().map_or(0, Map::len),
                    line["error"]
                )
            })
            .collect();
        same(
            &seen.join("\n"),
            &[
                "\"adopted\" 1 true {\"new\":1.0,\"old\":1.0} 1 null",
                "\"kept\" 0 true {\"new\":0.5,\"old\":1.0} 0 null",
                "\"failed\" 0 true null 0 \"question: pplx: output: EOF while parsing a value at line 1 column 0\"",
            ]
            .join("\n"),
        )?;
        // the first decay: the harmless note stays retired, the one that loses the example is put
        // back with its own revert line
        let decays: Vec<String> = fs::read_to_string(format!("{weekly}/{today}"))?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["kind"] == "rewrite")
            .take(3)
            .map(|line| {
                format!(
                    "{} {} {}",
                    line["op"],
                    line["from"][0]["path"].as_str().unwrap_or_default(),
                    line["reason"]
                )
            })
            .collect();
        same(
            &format!(
                "{} {} {}",
                decays.join("\n"),
                fs::exists(format!("{weekly}/memories/-q/feedback_dull.md"))?,
                fs::exists(format!("{weekly}/memories/-q/feedback_vpn.md"))?
            ),
            "\"prune\" -q/feedback_dull.md \"decay: strength 0 under 0.1\"\n\"prune\" -q/feedback_vpn.md \"decay: strength 0 under 0.1\"\n\"revert\"  \"order: eval 1.0 \u{2192} 0.5\" false true",
        )?;
        let pulled = [
            ("PATH", path.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", weekly.as_str()),
        ];
        drop(sandman(
            &pulled,
            &["recall", "--cue", "deploy behind the vpn"],
            "",
        )?);
        same(
            &format!(
                "{} {} {} {}",
                fs::read_to_string(format!("{weekly}/prompts/question.md"))?,
                fs::read_to_string(format!("{weekly}/pplx.in"))?
                    .lines()
                    .last()
                    .unwrap_or_default()
                    .contains("sample: better question?"),
                fs::read_to_string(format!("{weekly}/reflector.sh.worse"))?
                    .contains("<question>\nsample: better question?\n</question>"),
                fs::read_to_string(format!("{weekly}/memories/-q/feedback_vpn.md"))? == vpn
            ),
            "sample: better question? true true true",
        )?;
        same(
            &sandman(&pulled, &["check"], "")?,
            "0\ncheck: 2 notes, 0 held, 0 released: clean\n",
        )
    }

    /// `chart` into a pipe whose reader is gone ends quietly: exit 0, nothing on stderr.
    #[test]
    fn closed() -> Outcome {
        let (reader, writer) = io::pipe()?;
        drop(reader);
        let out = Command::new(env!("CARGO_BIN_EXE_sandman"))
            .arg("chart")
            .env("SANDMAN_MACHINE", "studio")
            .env("SANDMAN_ROOT", temp("closed")?)
            .stdout(writer)
            .output()?;
        same(
            &format!("{}{}", out.status.success(), String::from_utf8(out.stderr)?),
            "true",
        )
    }

    /// Without `SANDMAN_MACHINE`, `chart` mints `<root>/machine` once and reads it after; an
    /// absent root charts as empty lists.
    #[test]
    fn machine() -> Outcome {
        let root = format!("{}/absent", temp("machine")?);
        let envs = [("SANDMAN_ROOT", root.as_str())];
        let runs = [
            sandman(&envs, &["chart"], "")?,
            sandman(&envs, &["chart"], "")?,
        ];
        let id = fs::read_to_string(format!("{root}/machine"))?;
        let got = runs.iter().map(|run| {
            let chart: Value = serde_json::from_str(run.get(2..).unwrap_or_default())?;
            Ok(format!(
                "{} {} {} {}",
                chart["active"], chart["machine"], chart["memories"], chart["taken"]
            ))
        });
        same(
            &format!(
                "{} {}",
                id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
                got.collect::<Result<Vec<_>, serde_json::Error>>()?
                    .join(" ")
            ),
            &format!("true [] \"{id}\" [] [] [] \"{id}\" [] []"),
        )
    }

    /// `mcp` over stdio: a modern `server/discover` refused so Claude Code falls back to
    /// `initialize`, the client's version echoed when known, else the latest; notifications
    /// unanswered; `tools/list` the seven tools; each call the verb's stdout, a failure its stderr
    /// line with `isError` (`due` with and without `all`, a close, an unknown id, a push);
    /// protocol errors for an unknown tool and for a line that is no request; EOF exits 0. The
    /// session is `$CLAUDE_CODE_SESSION_ID`, a call's `session`, else one minted for the process,
    /// and a pull repeats nothing the session was sent.
    #[test]
    fn mcp() -> Outcome {
        let root = fs::canonicalize(temp("mcp")?)?
            .to_str()
            .ok_or("root")?
            .to_owned();
        plant(&root, &CORPUS)?;
        let work = format!("{root}/work");
        fs::create_dir_all(&work)?;
        let call = |id: u8, name: &str, arguments: Value| {
            json!({"id": id, "jsonrpc": "2.0", "method": "tools/call", "params": {"arguments": arguments, "name": name}}).to_string()
        };
        let cue = json!({"budget": 1000u16, "cue": "add a clock to the alpha tests"});
        let lines = [
            r#"{"id":"probe","jsonrpc":"2.0","method":"server/discover","params":{}}"#.to_owned(),
            r#"{"id":0,"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#.to_owned(),
            r#"{"id":1,"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"1900-01-01"}}"#.to_owned(),
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned(),
            r#"{"id":2,"jsonrpc":"2.0","method":"ping"}"#.to_owned(),
            r#"{"id":3,"jsonrpc":"2.0","method":"tools/list"}"#.to_owned(),
            call(4, "recall", cue.clone()),
            call(5, "recall", cue),
            call(6, "recall", json!({"cue": "x", "session": "nope"})),
            call(7, "show", json!({"path": "-work-alpha/project_vpn.md"})),
            call(8, "show", Value::Null),
            call(9, "remember", json!({"body": "sample: by tool"})),
            call(10, "remember", json!({})),
            call(11, "nap", json!({})),
            call(12, "due", json!({"all": true})),
            call(13, "done", json!({"id": "0a1b", "note": "sample: by tool"})),
            call(14, "due", json!({"all": false})),
            call(15, "drop", json!({"id": "zz"})),
            call(16, "defer", json!({"id": "6e7f", "when": "+1w"})),
            call(17, "rethink", json!({"path": "-work-alpha/project_vpn.md", "verdict": "used", "why": "sample: by tool"})),
            call(18, "rethink", json!({"path": "-work-alpha/project_vpn.md", "verdict": "bogus"})),
            "not json".to_owned(),
            "[]".to_owned(),
            String::new(),
        ];
        let session = format!("{ID}c");
        let envs = [
            ("CLAUDE_CODE_SESSION_ID", session.as_str()),
            ("SANDMAN_GROVE", "common"),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", &root),
            ("SANDMAN_SCORERS", ""),
            ("SANDMAN_TODAY", "2026-11-14"),
        ];
        let out = ran(
            command(&envs, &["mcp"]).current_dir(&work),
            &lines.join("\n"),
        )?;
        let mut got = out.lines().take(1).map(str::to_owned).collect::<Vec<_>>();
        for line in out.lines().skip(1) {
            let mut reply: Value = serde_json::from_str(line)?;
            if reply["id"] == 3u8 {
                // the descriptions are prose; the names and their arguments are the contract
                let tools = reply["result"]["tools"]
                    .as_array()
                    .ok_or("tools")?
                    .iter()
                    .map(|tool| {
                        let schema = &tool["inputSchema"];
                        format!(
                            "{} {} {}",
                            tool["name"],
                            schema["required"],
                            schema["properties"]
                                .as_object()
                                .map(|keys| keys.keys().cloned().collect::<Vec<_>>().join(","))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>();
                reply["result"] = tools.join(" | ").into();
            }
            got.push(reply.to_string());
        }
        // no session in the env: one minted, the same for every call; a call's own wins
        let thanks = call(0, "recall", json!({"cue": "thanks"}));
        let own = call(
            1,
            "recall",
            json!({"cue": "thanks", "session": format!("{ID}d")}),
        );
        drop(sandman(
            &envs[1..],
            &["mcp"],
            &[thanks.as_str(), &thanks, &own, ""].join("\n"),
        )?);
        let mut minted = BTreeSet::new();
        for line in ledger(&root)?.lines() {
            let entry: Value = serde_json::from_str(line)?;
            let owner = entry["session"].as_str().ok_or("session")?;
            let shown = owner.strip_prefix(ID).unwrap_or_else(|| {
                let _: bool = minted.insert(owner.to_owned());
                "minted"
            });
            got.push(format!("{} {shown}", entry["kind"]));
        }
        let key = root.replace(|letter: char| !letter.is_ascii_alphanumeric(), "-");
        same(
            &format!("{:?}", minted.iter().map(String::len).collect::<Vec<_>>()),
            "[36]",
        )?;
        same(
            &got.join("\n")
                .replace(&key, "<key>")
                .replace(&root, "<root>"),
            "0\n{\"error\":{\"code\":-32601,\"message\":\"Method not found\"},\"id\":\"probe\",\"jsonrpc\":\"2.0\"}\n{\"id\":0,\"jsonrpc\":\"2.0\",\"result\":{\"capabilities\":{\"tools\":{}},\"protocolVersion\":\"2025-06-18\",\"serverInfo\":{\"name\":\"sandman\",\"version\":\"0.1.0\"}}}\n{\"id\":1,\"jsonrpc\":\"2.0\",\"result\":{\"capabilities\":{\"tools\":{}},\"protocolVersion\":\"2025-11-25\",\"serverInfo\":{\"name\":\"sandman\",\"version\":\"0.1.0\"}}}\n{\"id\":2,\"jsonrpc\":\"2.0\",\"result\":{}}\n{\"id\":3,\"jsonrpc\":\"2.0\",\"result\":\"\\\"defer\\\" [\\\"what\\\",\\\"when\\\"] about,id,session,what,when | \\\"done\\\" [\\\"id\\\"] id,note,session | \\\"drop\\\" [\\\"id\\\"] id,note,session | \\\"due\\\" [] all,session | \\\"recall\\\" [\\\"cue\\\"] about,budget,cue,session | \\\"remember\\\" [\\\"body\\\"] about,body,session,topic,type | \\\"rethink\\\" [\\\"path\\\",\\\"verdict\\\"] path,session,verdict,why | \\\"show\\\" [\\\"path\\\"] path,session\"}\n{\"id\":4,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"recall \u{b7} add a clock to the alpha tests \u{b7} 5 of 6 \u{b7} lexical: embed failed\\n1.00 Pass a clock in (feedback \u{b7} -work-alpha/feedback_clock.md) \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\\n.25 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\\n.19 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\\n.00 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\\n.00 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\\nread one in full: sandman show <path>\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":5,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"recall \u{b7} add a clock to the alpha tests \u{b7} 1 of 6 \u{b7} lexical: embed failed\\n.00 Beta pins its node version (project \u{b7} -work-beta/project_node.md) \u{2014} node 22 from mise\\nread one in full: sandman show <path>\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":6,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman: --session takes a session id\\n\",\"type\":\"text\"}],\"isError\":true}}\n{\"id\":7,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"Alpha deploys need the vpn (project) \u{b7} 2026-11-05T00:00:00Z\\nConnect first.\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":8,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman show: no memory  (want [traces/]<bank>/<file>.md or knowledge/<topic>/<file>.md under <root>)\\n\",\"type\":\"text\"}],\"isError\":true}}\n{\"id\":9,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman show traces/<key>-work/feedback_sample_by_tool.md\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":10,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman remember: takes a non-empty \\\"<body>\\\" first and --type user|feedback|project|reference, or knowledge|playbook with --topic <slug>\\n\",\"type\":\"text\"}],\"isError\":true}}\n{\"error\":{\"code\":-32602,\"message\":\"Unknown tool: nap\"},\"id\":11,\"jsonrpc\":\"2.0\"}\n{\"id\":12,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"due \u{b7} deferred work: raise it with the person, never start it unasked\\n  \u{b7} 0a1b2c3d 2026-11-03 \u{2014} Rerun the alpha bench on the new box (~/work/alpha)\\n  \u{b7} 6e7f8a9b 2026-11-10 \u{2014} Draft the beta release notes\\n  \u{b7} 4e5f6a7b waiting: after grove ships \u{2014} Cut sandman over to the rewrite\\n  \u{b7} 8c9d0e1f 2099-01-01 \u{2014} Renew the signing key\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":13,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"0a1b2c3d done\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":14,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"due \u{b7} deferred work: raise it with the person, never start it unasked\\n  \u{b7} 6e7f8a9b 2026-11-10 \u{2014} Draft the beta release notes\\n  \u{b7} 4e5f6a7b waiting: after grove ships \u{2014} Cut sandman over to the rewrite\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":15,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman drop: zz is not one intention's id (0 match)\\n\",\"type\":\"text\"}],\"isError\":true}}\n{\"id\":16,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"6e7f8a9b 2026-11-21\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":17,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"rethink: used -work-alpha/project_vpn.md\\n\",\"type\":\"text\"}],\"isError\":false}}\n{\"id\":18,\"jsonrpc\":\"2.0\",\"result\":{\"content\":[{\"text\":\"sandman rethink: takes <path> first and one of --irrelevant, --used, --wrong, --stale\\n\",\"type\":\"text\"}],\"isError\":true}}\n{\"error\":{\"code\":-32700,\"message\":\"Parse error\"},\"id\":null,\"jsonrpc\":\"2.0\"}\n{\"error\":{\"code\":-32700,\"message\":\"Parse error\"},\"id\":null,\"jsonrpc\":\"2.0\"}\n\"recall\" c\n\"recall\" c\n\"show\" c\n\"remember\" c\n\"done\" c\n\"push\" c\n\"rethink\" c\n\"recall\" minted\n\"recall\" minted\n\"recall\" d",
        )
    }

    /// `forget` erases every store's copy of one session and records nothing: its transcripts and
    /// sidecars in every project, archived copies, pointer, its traces, memories and knowledge pages
    /// (by `session:`) and their embeddings, its pruned copies and the ops on them, the ledger and
    /// log lines naming it, encode's run files when they hold it and any other naming it; a merged
    /// memory's source and an intention keep themselves, without it. Again: nothing to forget. A bad
    /// id is exit 2, a failed removal exit 1.
    #[test]
    fn forget() -> Outcome {
        let root = temp("forget")?;
        let claude = format!("{root}/claude");
        let envs = [
            ("CLAUDE_CONFIG_DIR", claude.as_str()),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let note = |session: &str, source: &str| {
            format!(
                "---\nname: sample\ntype: feedback\nsession: {session}\nsource: {source}\n---\n\nsample body\n"
            )
        };
        let (mine, other) = (
            note("@a", "remember 2026-11-09T09:00:00Z \u{b7} @a"),
            note("@b", "encode \u{b7} @b"),
        );
        // the id comes off a `sessions:` line, the line with it when it was the only one
        let merged = note(
            "@b",
            "consolidate 2026-11-10T04:00:00Z \u{b7} @a \u{b7} model=opus",
        )
        .replace("source:", "sessions: @a @c\nsource:");
        let backfilled = other.replace("source:", "sessions: @a\nsource:");
        // a rewrite line keeps its other sessions, the line with it: the notes it ended stay
        // accounted for; one naming it past `from` goes
        let rewrite = r#"{"at":"2026-11-09T09:41:00Z","from":[{"digest":"d","id":"aaaaaaaaaaaa","path":"traces/-work-alpha/feedback_a.md","sessions":["@a"]},{"digest":"e","id":"bbbbbbbbbbbb","path":"-work-alpha/feedback_merged.md","sessions":["@a","@c"]}],"kind":"rewrite","op":"merge","reason":null,"to":{"id":"bbbbbbbbbbbb","path":"-work-alpha/feedback_merged.md"}}"#;
        let ledger = [
            r#"{"at":"2026-11-09T08:00:00Z","kind":"start","session":"@a"}"#,
            r#"{"at":"2026-11-09T08:01:00Z","kind":"start","session":"@b"}"#,
            r#"{"archived":"/r/.archive/claude/2026/11/09/093005-projects--work-alpha-@a.jsonl","at":"2026-11-09T09:30:00Z","kind":"end","outcome":"taken","session":"@a"}"#,
            r#"{"at":"2026-11-09T09:31:00Z","kind":"encode","outcome":"encoded","session":"@a"}"#,
            r#"{"at":"2026-11-09T09:32:00Z","kind":"guard","rationale":"sample","session":"@a","tool":null}"#,
            r#"{"at":"2026-11-09T09:40:00Z","kind":"consolidate","outcome":"consolidated"}"#,
            rewrite,
            r#"{"at":"2026-11-09T09:42:00Z","from":[{"digest":"f","id":"cccccccccccc","path":"-work-alpha/project_old.md","sessions":[]}],"kind":"rewrite","op":"prune","reason":"@a said so","to":null}"#,
        ]
        .join("\n");
        let embeddings = "{\"h\":\"1\",\"path\":\"traces/-work-alpha/feedback_a.md\"}\n{\"h\":\"2\",\"path\":\"traces/-work-alpha/feedback_b.md\"}\n{\"h\":\"3\",\"path\":\"-work-alpha/feedback_kept.md\"}\n{\"h\":\"4\",\"path\":\"knowledge/launchd/playbook_a.md\"}\n{\"h\":\"5\",\"path\":\"traces/@launchd/knowledge_a.md\"}\nnot json\n";
        let ops = r#"{"ops":[{"op":"keep","trace":"feedback_a.md"},{"op":"merge","memory":"feedback_merged.md","trace":"feedback_b.md"},{"memory":"project_old.md","op":"prune","reason":"stale"}]}"#;
        plant(
            &root,
            &[
                ("claude/projects/-work-alpha/@a.jsonl", "{}\n"),
                (
                    "claude/projects/-work-alpha/@a/subagents/agent.jsonl",
                    "{}\n",
                ),
                ("claude/projects/-work-alpha/@b.jsonl", "{}\n"),
                ("claude/projects/-work-beta/@a.jsonl", "{}\n"),
                (
                    ".archive/claude/2026/11/09/093005-projects--work-alpha-@a.jsonl",
                    "{}\n",
                ),
                (
                    ".archive/claude/2026/11/09/093005-projects--work-alpha-@a-dir/agent.jsonl",
                    "{}\n",
                ),
                (
                    ".archive/claude/2026/11/09/120000-projects--work-alpha-@b.jsonl",
                    "{}\n",
                ),
                (".pruned/2026/11/10/040000--work-alpha-feedback_a.md", &mine),
                (
                    ".pruned/2026/11/10/040000--work-alpha-feedback_b.md",
                    &other,
                ),
                (".pruned/2026/11/10/040000--work-alpha-ops.json", ops),
                (
                    ".pruned/2026/11/10/040001--work-alpha-feedback_merged.md",
                    &merged,
                ),
                ("embeddings.jsonl", embeddings),
                (
                    "eval/recall.jsonl",
                    "{\"session\":\"@a\"}\n{\"session\":\"@b\"}\n",
                ),
                (
                    "intentions/1f2e3d4c.md",
                    "---\ndue: 2026-11-12\nsession: @a\nstate: open\n---\n\nsample\n",
                ),
                (
                    "intentions/9c8b7a6d.md",
                    "---\ndue: 2026-11-12\nsession: @b\nstate: open\n---\n\nsample\n",
                ),
                ("knowledge/launchd/playbook_a.md", &mine),
                ("ledger/2026/11/09.jsonl", &ledger),
                (
                    "ledger/2026/11/10.jsonl",
                    r#"{"at":"2026-11-10T08:00:00Z","kind":"end","session":"@b"}"#,
                ),
                ("memories/.recent/@a.json", "{}\n"),
                ("memories/.recent/@b.json", "{}\n"),
                ("memories/-work-alpha/feedback_kept.md", &mine),
                ("memories/-work-alpha/feedback_merged.md", &merged),
                ("memories/-work-alpha/project_other.md", &backfilled),
                ("run/consolidate.in", "session: @a\n"),
                ("run/consolidate.out", "{}\n"),
                ("run/encode.err", ""),
                ("run/encode.in", "# episode\n"),
                ("run/encode.out", "{}\n"),
                ("run/reflect.in", "sample\n"),
                (
                    "run/serve.log",
                    "{\"event\":\"take\",\"session\":\"@a\"}\n{\"event\":\"take\",\"session\":\"@b\"}\n",
                ),
                (
                    "run/serve.log.1",
                    "{\"event\":\"take\",\"session\":\"@b\"}\n",
                ),
                ("run/serve.pid", "1"),
                ("traces/-work-alpha/feedback_a.md", &mine),
                ("traces/-work-alpha/feedback_b.md", &other),
                ("traces/@launchd/knowledge_a.md", &mine),
            ],
        )?;
        let forget = |letter: &str| sandman(&envs, &["forget", &format!("{ID}{letter}")], "");
        same(&forget("a")?, "0\nforgot: 15 removed, 9 rewritten\n")?;
        // what is left, each file under the root by path, and the rewritten ones' text
        let mut left = Vec::new();
        let mut dirs = vec![PathBuf::from(&root)];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir)?.flatten() {
                if entry.file_type()?.is_dir() {
                    dirs.push(entry.path());
                } else {
                    left.push(
                        entry
                            .path()
                            .to_string_lossy()
                            .replace(&format!("{root}/"), "")
                            .replace(ID, "@"),
                    );
                }
            }
        }
        left.sort();
        let read = |path: &str| {
            fs::read_to_string(format!("{root}/{path}")).map(|held| held.replace(ID, "@"))
        };
        same(
            &format!(
                "{}\n{}{}{}{}{}{}{}{}{}",
                left.join("\n"),
                read("ledger/2026/11/09.jsonl")?,
                read(".pruned/2026/11/10/040000--work-alpha-ops.json")?,
                read(".pruned/2026/11/10/040001--work-alpha-feedback_merged.md")?,
                read("memories/-work-alpha/feedback_merged.md")?,
                read("memories/-work-alpha/project_other.md")?,
                read("intentions/1f2e3d4c.md")?,
                read("embeddings.jsonl")?,
                read("eval/recall.jsonl")?,
                read("run/serve.log")?,
            ),
            &format!(
                "{}\n{}\n{}\n{}\n{}{}{}{}{}{}{}",
                [
                    ".archive/claude/2026/11/09/120000-projects--work-alpha-@b.jsonl",
                    ".pruned/2026/11/10/040000--work-alpha-feedback_b.md",
                    ".pruned/2026/11/10/040000--work-alpha-ops.json",
                    ".pruned/2026/11/10/040001--work-alpha-feedback_merged.md",
                    "claude/projects/-work-alpha/@b.jsonl",
                    "embeddings.jsonl",
                    "eval/recall.jsonl",
                    "intentions/1f2e3d4c.md",
                    "intentions/9c8b7a6d.md",
                    "ledger/2026/11/09.jsonl",
                    "ledger/2026/11/10.jsonl",
                    "memories/-work-alpha/feedback_merged.md",
                    "memories/-work-alpha/project_other.md",
                    "memories/.recent/@b.json",
                    "run/consolidate.out",
                    "run/reflect.in",
                    "run/serve.log",
                    "run/serve.log.1",
                    "run/serve.pid",
                    "traces/-work-alpha/feedback_b.md",
                ]
                .join("\n"),
                r#"{"at":"2026-11-09T08:01:00Z","kind":"start","session":"@b"}"#,
                r#"{"at":"2026-11-09T09:40:00Z","kind":"consolidate","outcome":"consolidated"}"#,
                rewrite.replace(r#"["@a"]"#, "[]").replace(r#""@a","#, ""),
                r#"{"ops":[{"memory":"feedback_merged.md","op":"merge","trace":"feedback_b.md"},{"memory":"project_old.md","op":"prune","reason":"stale"}]}"#,
                note(
                    "@b",
                    "consolidate 2026-11-10T04:00:00Z \u{b7} - \u{b7} model=opus"
                )
                .replace("source:", "sessions: @c\nsource:")
                .repeat(2),
                other,
                "---\ndue: 2026-11-12\nstate: open\n---\n\nsample\n",
                "{\"h\":\"2\",\"path\":\"traces/-work-alpha/feedback_b.md\"}\nnot json\n",
                "{\"session\":\"@b\"}\n",
                "{\"event\":\"take\",\"session\":\"@b\"}\n",
            ),
        )?;
        same(&forget("a")?, "0\nnothing to forget\n")?;
        same(
            &sandman(&envs, &["forget", "a"], "")?,
            "2\nsandman forget: takes a session id\n",
        )?;
        let locked = format!("{claude}/projects/-work-alpha");
        fs::set_permissions(&locked, Permissions::from_mode(0o555))?;
        let failed = forget("b");
        fs::set_permissions(&locked, Permissions::from_mode(0o755))?;
        same(
            &failed?,
            "1\nsandman forget: Permission denied (os error 13)\n",
        )
    }

    /// `forget` rewriting today's ledger while other processes append to it loses none of their
    /// lines: each waits on the lock and writes to the file that replaced it.
    #[test]
    fn forget_race() -> Outcome {
        let root = temp("forget-race")?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let mark = |letter: &str| {
            sandman(
                &envs,
                &["mark"],
                &format!(r#"{{"kind":"start","session":"{ID}{letter}"}}"#),
            )
        };
        let marks = thread::scope(|scope| -> Result<usize, Box<dyn Error>> {
            let writers = [(); 3].map(|()| {
                scope.spawn(|| {
                    (0u8..30)
                        .filter(|_| mark("b").is_ok_and(|out| out == "0\n"))
                        .count()
                })
            });
            for _ in 0u8..20 {
                same(&mark("a")?, "0\n")?;
                same(
                    sandman(&envs, &["forget", &format!("{ID}a")], "")?
                        .get(..9)
                        .unwrap_or_default(),
                    "0\nforgot:",
                )?;
            }
            Ok(writers
                .into_iter()
                .map(|writer| writer.join().unwrap_or_default())
                .sum())
        })?;
        let lines = ledger(&root)?;
        same(
            &format!(
                "{marks} {} {}",
                lines.matches(&format!("{ID}b")).count(),
                lines.matches(&format!("{ID}a")).count()
            ),
            "90 90 0",
        )
    }

    /// A `mark` waiting on the lock of a ledger file that is replaced meanwhile (as `forget`
    /// replaces it) opens the replacement and writes there, every time: the race `forget_race`
    /// only makes likely, forced. An attempt whose `mark` opened the file after the swap (it then
    /// writes at once, unlocked) proves nothing and is run again.
    #[test]
    fn forget_reopen() -> Outcome {
        let root = temp("forget-reopen")?;
        let today = format!("{root}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?);
        fs::create_dir_all(PathBuf::from(&today).parent().ok_or("parent")?)?;
        let reopened = (0u8..5).try_fold(false, |done, _| -> Result<bool, Box<dyn Error>> {
            if done {
                return Ok(true);
            }
            let held = File::create(&today)?;
            held.lock()?;
            let mut mark = command(
                &[("SANDMAN_MACHINE", "studio"), ("SANDMAN_ROOT", &root)],
                &["mark"],
            )
            .stdin(Stdio::piped())
            .spawn()?;
            mark.stdin
                .take()
                .ok_or("stdin")?
                .write_all(format!(r#"{{"kind":"start","session":"{ID}a"}}"#).as_bytes())?;
            thread::sleep(Duration::from_millis(300));
            fs::write(format!("{today}.new"), "")?;
            fs::rename(format!("{today}.new"), &today)?;
            thread::sleep(Duration::from_millis(100));
            let waited = fs::read_to_string(&today)?.is_empty();
            drop(held);
            same(&format!("{:?}", mark.wait()?.code()), "Some(0)")?;
            Ok(waited && fs::read_to_string(&today)?.contains(&format!("{ID}a")))
        })?;
        same(&reopened.to_string(), "true")
    }

    /// `forget` of a session whose note is the `to` of rewrite lines (a keep, a revise, a trace of
    /// another session merged in) nulls each `to` and drops that note's entries, so no line names
    /// it and `check` stays clean: no `to` left pointing at a note that is gone.
    #[test]
    fn forget_lineage() -> Outcome {
        let root = temp("forget-lineage")?;
        let entry = |id: &str, path: &str, letter: char| json!({"digest": "x", "id": id, "path": path, "sessions": [format!("{ID}{letter}")]});
        let into = json!({"id": "a00000000001", "path": "-w/feedback_x.md"});
        let line = |op: &str, from: Value, to: &Value| json!({"at": "2026-11-01T00:00:00Z", "from": from, "kind": "rewrite", "machine": "studio", "model": "opus", "op": op, "reason": null, "to": to});
        let lines = [
            line(
                "keep",
                json!([entry("a00000000001", "traces/-w/feedback_x.md", 'a')]),
                &into,
            ),
            line(
                "merge",
                json!([
                    entry("a00000000002", "traces/-w/feedback_y.md", 'b'),
                    entry("a00000000001", "-w/feedback_x.md", 'a')
                ]),
                &into,
            ),
            line(
                "revise",
                json!([entry("a00000000001", "-w/feedback_x.md", 'a')]),
                &into,
            ),
        ]
        .map(|row| row.to_string())
        .join("\n");
        plant(
            &root,
            &[
                ("ledger/2026/11/01.jsonl", &lines),
                (
                    "memories/-w/feedback_x.md",
                    "---\nid: a00000000001\nname: X\nsessions: @b\nsession: @a\n---\n\nsample\n",
                ),
            ],
        )?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        same(
            &sandman(&envs, &["check"], "")?,
            "0\ncheck: 1 notes, 0 held, 0 released: clean\n",
        )?;
        same(
            &sandman(&envs, &["forget", &format!("{ID}a")], "")?,
            "0\nforgot: 1 removed, 1 rewritten\n",
        )?;
        same(
            &format!("{}{}", sandman(&envs, &["check"], "")?, ledger(&root)?),
            &[
                "0\ncheck: 0 notes, 0 held, 0 released: clean\n".to_owned(),
                [
                    line("keep", json!([]), &Value::Null),
                    line(
                        "merge",
                        json!([entry("a00000000002", "traces/-w/feedback_y.md", 'b')]),
                        &Value::Null,
                    ),
                    line("revise", json!([]), &Value::Null),
                ]
                .map(|mut row| {
                    row["at"] = "A".into();
                    row.to_string().replace('@', ID)
                })
                .join("\n"),
            ]
            .concat(),
        )
    }

    /// `mark` refuses bad stdin with exit 2 and no write (a guard without a rationale too), appends
    /// a good mark to today's file, a guard's rationale one-lined to 1,000 characters, and exits 1
    /// when the root cannot hold one.
    #[test]
    fn mark() -> Outcome {
        let root = temp("mark")?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        for bad in [
            "not json",
            "{}",
            &format!(r#"{{"kind":"nap","session":"{ID}a"}}"#),
            r#"{"kind":"start","session":"short"}"#,
            &format!(r#"{{"kind":"guard","session":"{ID}a","rationale":7}}"#),
        ] {
            same(
                sandman(&envs, &["mark"], bad)?.get(..2).unwrap_or_default(),
                "2\n",
            )?;
        }
        same(&fs::read_dir(&root)?.count().to_string(), "0")?;
        let clock = || {
            Command::new("date")
                .args(["-u", "+%Y-%m-%dT%H:%M"])
                .output()
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let before = clock()?;
        let start = format!(
            r#"{{"cwd":"/w","interactive":true,"kind":"start","reason":"startup","resume":"r","session":"{ID}a","surface":"cli"}}"#
        );
        same(
            &format!(
                "{}{}",
                sandman(&envs, &["mark"], &start)?,
                sandman(
                    &envs,
                    &["mark"],
                    &format!(r#"{{"kind":"end","session":"{ID}a"}}"#)
                )?
            ),
            "0\n0\n",
        )?;
        let denied = json!({"kind": "guard", "rationale": format!("never\n  force-push {}", "x".repeat(1200)), "session": format!("{ID}a"), "tool": "Bash"});
        same(
            &format!(
                "{}{}",
                sandman(&envs, &["mark"], &denied.to_string())?,
                sandman(
                    &envs,
                    &["mark"],
                    &format!(r#"{{"kind":"guard","rationale":"ask first","session":"{ID}a"}}"#)
                )?
            ),
            "0\n0\n",
        )?;
        let after = clock()?;
        let lines = fs::read_to_string(format!(
            "{root}/ledger/{}.jsonl",
            before.get(..10).ok_or("date")?.replace('-', "/")
        ))?;
        let stamps = lines
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line)
                    .map(|mark| mark["at"].as_str().unwrap_or_default().to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        same(
            &stamps
                .iter()
                .all(|stamp| {
                    stamp.len() == 20
                        && stamp.ends_with('Z')
                        && [&before, &after]
                            .iter()
                            .any(|minute| stamp.starts_with(minute.as_str()))
                })
                .to_string(),
            "true",
        )?;
        same(
            &lines,
            &format!(
                "{{\"at\":\"{}\",\"cwd\":\"/w\",\"interactive\":true,\"kind\":\"start\",\"machine\":\"studio\",\"reason\":\"startup\",\"resume\":\"r\",\"session\":\"{ID}a\",\"surface\":\"cli\"}}\n{{\"at\":\"{}\",\"cwd\":null,\"interactive\":null,\"kind\":\"end\",\"machine\":\"studio\",\"reason\":null,\"resume\":null,\"session\":\"{ID}a\",\"surface\":null}}\n{{\"at\":\"{}\",\"kind\":\"guard\",\"machine\":\"studio\",\"rationale\":\"never force-push {}\",\"session\":\"{ID}a\",\"tool\":\"Bash\"}}\n{{\"at\":\"{}\",\"kind\":\"guard\",\"machine\":\"studio\",\"rationale\":\"ask first\",\"session\":\"{ID}a\",\"tool\":null}}\n",
                stamps.first().ok_or("start")?,
                stamps.get(1).ok_or("end")?,
                stamps.get(2).ok_or("guard")?,
                "x".repeat(983),
                stamps.get(3).ok_or("guard")?
            ),
        )?;
        fs::write(format!("{root}/file"), "")?;
        let out = sandman(
            &[
                ("SANDMAN_MACHINE", "studio"),
                ("SANDMAN_ROOT", &format!("{root}/file")),
            ],
            &["mark"],
            &start,
        )?;
        same(out.get(..16).unwrap_or_default(), "1\nsandman mark: ")
    }

    /// A day's ledger file never passes 1,000,000 bytes, four processes appending at once: the
    /// line that would take it past goes whole to the day's next file, which sorts after it, the
    /// tenth and eleventh too; only a longer line does, alone in its own. `forget` reaches every
    /// file, and a line after it still lands in the newest, not one it emptied.
    #[test]
    fn mark_cap() -> Outcome {
        let root = temp("mark-cap")?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let mark = |letter: &str, size: usize| {
            let line = json!({"cwd": "x".repeat(size), "kind": "start", "session": format!("{ID}{letter}")});
            sandman(&envs, &["mark"], &line.to_string()).is_ok_and(|out| out == "0\n")
        };
        // the month's files in name order: each name past the day's two digits, its lines, `!`
        // past the limit
        let month = format!("{root}/ledger/{}", date(&["+%Y/%m"])?);
        let files = || -> Result<String, Box<dyn Error>> {
            let mut paths = fs::read_dir(&month)?
                .map(|entry| entry.map(|file| file.path()))
                .collect::<Result<Vec<_>, _>>()?;
            paths.sort();
            let mut found = Vec::new();
            for path in paths {
                let whole = fs::read_to_string(&path)?;
                let file = path.file_name().and_then(|name| name.to_str());
                found.push(format!(
                    "{} {}{}",
                    file.and_then(|name| name.get(2..)).ok_or("name")?,
                    whole.lines().count(),
                    if whole.len() > 1_000_000 { "!" } else { "" }
                ));
            }
            Ok(found.join("\n"))
        };
        let marked = thread::scope(|scope| {
            [(); 4]
                .map(|()| scope.spawn(|| (0u8..6).filter(|_| mark("a", 300_000)).count()))
                .into_iter()
                .map(|writer| writer.join().unwrap_or_default())
                .sum::<usize>()
        });
        let full = ".jsonl 3\n_0001.jsonl 3\n_0002.jsonl 3\n_0003.jsonl 3\n_0004.jsonl 3\n_0005.jsonl 3\n_0006.jsonl 3\n_0007.jsonl 3";
        same(&format!("{marked}\n{}", files()?), &format!("24\n{full}"))?;
        let rest = [1_200_000, 10, 600_000, 600_000].map(|size| mark("a", size));
        same(
            &format!("{rest:?}\n{}", files()?),
            &format!(
                "[true, true, true, true]\n{full}\n_0008.jsonl 1!\n_0009.jsonl 2\n_0010.jsonl 1"
            ),
        )?;
        same(
            &sandman(&envs, &["forget", &format!("{ID}a")], "")?,
            "0\nforgot: 0 removed, 11 rewritten\n",
        )?;
        same(&mark("b", 10).to_string(), "true")?;
        same(
            files()?.split_once("_0009").ok_or("tenth")?.1,
            ".jsonl 0\n_0010.jsonl 1",
        )?;
        same(
            &sandman(&envs, &["chart"], "")?
                .contains(&format!("{ID}b"))
                .to_string(),
            "true",
        )
    }

    /// The seed then the pulls of one session, through the stub: the seed's stdout for a prompt
    /// with matches is `docs/data/recall-seed.txt`, its start mark the first ledger line, its recall
    /// line the always-set; the query embedded alone, then every candidate missing from the cache
    /// in lexical order, their lines appended (the key the reference's SHA-256); the fused top 15
    /// to pplx in one request, keyed in fused order; sent by noul, a tie newer first, none
    /// under `$SANDMAN_FLOOR`, the header naming the engine that answered and the ledger line its
    /// version; a later pull of the session repeats nothing sent, embeds only its query; a pull's
    /// stdout under a budget is
    /// `docs/data/recall-digest.txt`, and `$SANDMAN_RECALL_CAP` caps its lines. A seed ranks on
    /// stdin's `cue` when one is named (its line says `cued`), on the prompt when it is blank.
    #[test]
    fn recall() -> Outcome {
        let root = temp("recall")?;
        plant(&root, &CORPUS)?;
        let path = stub(&root)?;
        fs::write(
            format!("{root}/answers"),
            r#"{"answers":{"0":{"noul":0.8},"1":{"noul":0.9},"2":{"noul":0.7},"3":{"noul":0.7},"4":{"noul":0.2},"5":{"noul":0.1}},"usage":{"input_tokens":300},"version":"2026.11.4-1a2b3c4"}"#,
        )?;
        let session = format!("{ID}a");
        let run = |args: &[&str], stdin: &str, envs: &[(&str, &str)]| {
            let out = sandman(
                &[
                    [
                        ("HOME", root.as_str()),
                        ("PATH", &path),
                        ("SANDMAN_GROVE", "common"),
                        ("SANDMAN_MACHINE", "studio"),
                        ("SANDMAN_ROOT", &root),
                    ]
                    .as_slice(),
                    envs,
                ]
                .concat(),
                args,
                stdin,
            )?;
            let (head, tail) = out.split_once(" ms=").ok_or("no ms")?;
            Ok::<_, Box<dyn Error>>(format!(
                "{head} ms=N{}",
                tail.trim_start_matches(|digit: char| digit.is_ascii_digit())
            ))
        };
        let stats = |sent: u8, cut: u8| {
            format!(
                "recall: scorer=\"pplx\" embedded=true ask=true about=null ms=N tokens=300 considered=6 sent={sent} cut={cut}\n"
            )
        };
        let clocked = "add a clock to the alpha tests";
        same(
            &run(
                &["recall"],
                &format!(
                    r#"{{"session":"{session}","cue":" ","cwd":"/work/alpha","surface":"cli","interactive":true,"prompt":"{clocked}"}}"#
                ),
                &[],
            )?,
            &format!(
                "0\n{}{}",
                include_str!("../docs/data/recall-seed.txt"),
                stats(4, 0)
            ),
        )?;
        let query = |cue: &str| {
            format!(
                r#"{{"op":"embed","texts":["Instruct: Given what an AI coding agent is about to do, retrieve the memory notes it needs to do it correctly\nQuery: {cue}"]}}"#
            )
        };
        let clock = "/work/alpha \u{b7} Pass a clock in\nTests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\u{e9} clocks lose\nInject the clock.";
        let excerpts = [
            clock,
            "/work/alpha \u{b7} Alpha deploys need the vpn\nthe deploy host is private\nConnect first.",
            "/work/alpha \u{b7} The grammar lives in one file\nsrc/grammar.pest\nOne file.",
            "/work/beta \u{b7} Beta ties break by date\nnewer first\nNewer first.",
            "/work/beta \u{b7} Beta pins its node version\nnode 22 from mise\nmise use node 22.",
            "/work/beta \u{b7} Beta retries back off twice\na failed beta deploy retries twice, then stops\nTwice, then stop.",
        ];
        let first = fs::read_to_string(format!("{root}/embed.in"))?;
        same(
            &first,
            &format!(
                "{}\n{}\n",
                query(clocked),
                json!({"op": "embed", "texts": excerpts})
            ),
        )?;
        let cache = fs::read_to_string(format!("{root}/embeddings.jsonl"))?;
        same(
            cache.lines().next().unwrap_or_default(),
            r#"{"h":"07d90899acde5df83bab6d918500f882157ee06dba25045e7698fc308431a60f","path":"-work-alpha/feedback_clock.md","v":[0.7071067811865475,0.0,0.0,0.7071067811865475]}"#,
        )?;
        let asked = [
            ("/work/alpha", "Pass a clock in \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf"),
            ("/work/alpha", "Alpha deploys need the vpn \u{2014} the deploy host is private"),
            ("/work/alpha", "The grammar lives in one file \u{2014} src/grammar.pest"),
            ("/work/beta", "Beta ties break by date \u{2014} newer first"),
            ("/work/beta", "Beta pins its node version \u{2014} node 22 from mise"),
            ("/work/beta", "Beta retries back off twice \u{2014} a failed beta deploy retries twice, then stops"),
        ]
        .iter()
        .enumerate()
        .map(|(id, &(repository, memory))| format!(r#""{id}":{{"instructions":"Memory ({repository}): {memory}. Does the agent need this memory to carry out the request correctly?","type":"noul"}}"#))
        .collect::<Vec<_>>()
        .join(",");
        same(
            fs::read_to_string(format!("{root}/pplx.in"))?
                .lines()
                .next()
                .unwrap_or_default(),
            &format!(r#"{{"op":"decide","questions":{{{asked}}},"state":"{clocked}"}}"#),
        )?;
        same(
            &run(
                &[
                    "recall",
                    "--cue",
                    "then the beta release",
                    "--session",
                    &session,
                ],
                "",
                &[],
            )?,
            &format!(
                "0\nrecall \u{b7} then the beta release \u{b7} 2 of 6 \u{b7} pplx (infer 2026.11.4-1a2b3c4)\n.90 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\n.70 Beta pins its node version (project \u{b7} -work-beta/project_node.md) \u{2014} node 22 from mise\nread one in full: sandman show <path>\n{}",
                stats(2, 0)
            ),
        )?;
        same(
            &run(&["recall", "--cue", clocked, "--budget", "560"], "", &[])?,
            &format!(
                "0\n{}{}",
                include_str!("../docs/data/recall-digest.txt"),
                stats(3, 1)
            ),
        )?;
        same(
            &run(
                &["recall", "--cue", clocked],
                "",
                &[("SANDMAN_RECALL_CAP", "1")],
            )?,
            &format!(
                "0\nrecall \u{b7} {clocked} \u{b7} 1 of 6 \u{b7} pplx (infer 2026.11.4-1a2b3c4)\n.90 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\nread one in full: sandman show <path>\n{}",
                stats(1, 3)
            ),
        )?;
        // the cache read: every later pass embeds its query alone
        same(
            fs::read_to_string(format!("{root}/embed.in"))?
                .get(first.len()..)
                .unwrap_or_default(),
            &[
                query("then the beta release"),
                query(clocked),
                query(clocked),
                String::new(),
            ]
            .join("\n"),
        )?;
        // the judge's floor: the clock, first in the fused order, sorts last on its noul; of the
        // four at the floor of 0.3 or more the at-most of 3 cuts the one at it, the one just under
        // no candidate for the cap; `$SANDMAN_FLOOR` over every noul sends nothing, the seed its
        // header and footer alone
        fs::write(
            format!("{root}/answers"),
            r#"{"answers":{"0":{"noul":0.01},"1":{"noul":0.9},"2":{"noul":0.7},"3":{"noul":0.7},"4":{"noul":0.3},"5":{"noul":0.29}},"usage":{"input_tokens":300},"version":"2026.11.4-1a2b3c4"}"#,
        )?;
        same(
            &run(
                &["recall", "--cue", clocked],
                "",
                &[("SANDMAN_RECALL_CAP", "3")],
            )?,
            &format!(
                "0\nrecall \u{b7} {clocked} \u{b7} 3 of 6 \u{b7} pplx (infer 2026.11.4-1a2b3c4)\n.90 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\n.70 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\n.70 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\nread one in full: sandman show <path>\n{}",
                stats(3, 1)
            ),
        )?;
        let header = format!(
            "recall \u{b7} {clocked} \u{b7} 0 of 6 \u{b7} pplx (infer 2026.11.4-1a2b3c4)\n"
        );
        same(
            &run(
                &["recall", "--cue", clocked],
                "",
                &[("SANDMAN_FLOOR", "0.95")],
            )?,
            &format!("0\n{header}nothing recalled\n{}", stats(0, 0)),
        )?;
        same(
            &run(
                &["recall"],
                &format!(r#"{{"session":"{ID}b","prompt":"{clocked}"}}"#),
                &[("SANDMAN_FLOOR", "0.95")],
            )?,
            &format!(
                "0\n{}{header}read one in full: sandman show <path>\n{}",
                opening("b", false),
                stats(0, 0)
            ),
        )?;
        // a seed whose caller names a cue ranks on it, trimmed, in the prompt's place: the same
        // pass, and the judge's state is the cue
        same(
            &run(
                &["recall"],
                &format!(
                    r#"{{"session":"{ID}c","cue":" {clocked}\n","prompt":"a routine's whole document"}}"#
                ),
                &[("SANDMAN_FLOOR", "0.95")],
            )?,
            &format!(
                "0\n{}{header}read one in full: sandman show <path>\n{}",
                opening("c", false),
                stats(0, 0)
            ),
        )?;
        same(
            fs::read_to_string(format!("{root}/pplx.in"))?
                .lines()
                .last()
                .unwrap_or_default(),
            &format!(r#"{{"op":"decide","questions":{{{asked}}},"state":"{clocked}"}}"#),
        )?;
        let sent = |files: &[&str]| {
            files
                .iter()
                .map(|file| {
                    let score = [
                        ("-work-alpha/project_vpn.md", "0.9"),
                        ("-work-alpha/feedback_clock.md", "0.8"),
                        ("-work-beta/feedback_tie.md", "0.7"),
                        ("-work-alpha/reference_grammar.md", "0.7"),
                        ("-work-beta/project_node.md", "0.7"),
                        ("traces/-work-beta/feedback_retry.md", "0.9"),
                    ]
                    .iter()
                    .find(|pair| pair.0 == *file)
                    .map_or("", |pair| pair.1);
                    let id = if *file == "-work-alpha/project_vpn.md" {
                        r#""1a2b3c4d5e6f""#
                    } else {
                        "null"
                    };
                    format!(r#"{{"file":"{file}","id":{id},"score":{score}}}"#)
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let (vpn, clock_file, tie, grammar, node, retry) = (
            "-work-alpha/project_vpn.md",
            "-work-alpha/feedback_clock.md",
            "-work-beta/feedback_tie.md",
            "-work-alpha/reference_grammar.md",
            "-work-beta/project_node.md",
            "traces/-work-beta/feedback_retry.md",
        );
        // those the scorer was asked, in the cut's order: each rank from 1, its noul, and why
        // one was not sent
        let short = |rows: &[(u8, u8, &str, u8, &str)], outs: &[&str]| {
            rows.iter()
                .zip(outs)
                .map(|(&(bm25, cosine, file, fused, noul), out)| {
                    format!(
                        r#"{{"bm25":{bm25},"cosine":{cosine},"file":"{file}","fused":{fused},"noul":{noul},"out":{out}}}"#
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let asks = |outs: &[&str]| {
            short(
                &[
                    (2, 3, vpn, 2, "0.9"),
                    (1, 1, clock_file, 1, "0.8"),
                    (4, 4, tie, 4, "0.7"),
                    (3, 2, grammar, 3, "0.7"),
                    (5, 5, node, 5, "0.2"),
                    (6, 6, retry, 6, "0.1"),
                ],
                outs,
            )
        };
        let (budget, cap, low, seen) = (r#""budget""#, r#""cap""#, r#""low""#, r#""seen""#);
        let floored = |outs: &[&str]| {
            short(
                &[
                    (2, 3, vpn, 2, "0.9"),
                    (4, 4, tie, 4, "0.7"),
                    (3, 2, grammar, 3, "0.7"),
                    (5, 5, node, 5, "0.3"),
                    (6, 6, retry, 6, "0.29"),
                    (1, 1, clock_file, 1, "0.01"),
                ],
                outs,
            )
        };
        let line = |cue: &str, cut: u8, files: &[&str], id: &str, listed: &str| {
            format!(
                r#"{{"ask":true,"at":"A","considered":6,"cue":"{cue}","cut":{cut},"embedded":true,"engine":"2026.11.4-1a2b3c4","kind":"recall","machine":"studio","ms":0,"scorer":"pplx","sent":[{}],"session":{id},"shortlist":[{listed}],"tokens":300}}"#,
                sent(files)
            )
        };
        same(
            &ledger(&root)?,
            &[
                format!(
                    r#"{{"at":"A","cwd":"/work/alpha","interactive":true,"kind":"start","machine":"studio","reason":null,"resume":null,"session":"{session}","surface":"cli"}}"#
                ),
                format!(
                    r#"{{"always":["common/project_pinned.md","common/user_short.md","traces/common/user_terse.md"],"ask":true,"at":"A","considered":6,"cue":"{clocked}","cut":0,"embedded":true,"engine":"2026.11.4-1a2b3c4","kind":"recall","machine":"studio","ms":0,"scorer":"pplx","seed":true,"sent":[{}],"session":"{session}","shortlist":[{}],"tokens":300}}"#,
                    sent(&[vpn, clock_file, tie, grammar]),
                    asks(&["null", "null", "null", "null", low, low])
                ),
                line(
                    "then the beta release",
                    0,
                    &[retry, node],
                    &format!("\"{session}\""),
                    &short(
                        &[
                            (1, 3, retry, 2, "0.9"),
                            (2, 1, tie, 1, "0.8"),
                            (4, 5, clock_file, 4, "0.7"),
                            (3, 2, node, 3, "0.7"),
                            (6, 4, grammar, 5, "0.2"),
                            (5, 6, vpn, 6, "0.1"),
                        ],
                        &["null", seen, seen, "null", low, low],
                    ),
                ),
                line(
                    clocked,
                    1,
                    &[vpn, clock_file, tie],
                    "null",
                    &asks(&["null", "null", "null", budget, low, low]),
                ),
                line(
                    clocked,
                    3,
                    &[vpn],
                    "null",
                    &asks(&["null", cap, cap, cap, low, low]),
                ),
                line(
                    clocked,
                    1,
                    &[vpn, tie, grammar],
                    "null",
                    &floored(&["null", "null", "null", cap, low, low]),
                ),
                line(clocked, 0, &[], "null", &floored(&[low; 6])),
                format!(
                    r#"{{"always":["common/project_pinned.md","common/user_short.md","traces/common/user_terse.md"],"ask":true,"at":"A","considered":6,"cue":"{clocked}","cut":0,"embedded":true,"engine":"2026.11.4-1a2b3c4","kind":"recall","machine":"studio","ms":0,"scorer":"pplx","seed":true,"sent":[],"session":"{ID}b","shortlist":[{}],"tokens":300}}"#,
                    floored(&[low; 6])
                ),
                format!(
                    r#"{{"always":["common/project_pinned.md","common/user_short.md","traces/common/user_terse.md"],"ask":true,"at":"A","considered":6,"cue":"{clocked}","cued":true,"cut":0,"embedded":true,"engine":"2026.11.4-1a2b3c4","kind":"recall","machine":"studio","ms":0,"scorer":"pplx","seed":true,"sent":[],"session":"{ID}c","shortlist":[{}],"tokens":300}}"#,
                    floored(&[low; 6])
                ),
            ]
            .join("\n"),
        )
    }

    /// The sample seed's instructions and always-set, for another session; what is due only when a
    /// person is there.
    fn opening(letter: &str, interactive: bool) -> String {
        let sample = include_str!("../docs/data/recall-seed.txt");
        let at = |heading: &str| sample.find(heading).unwrap_or_default();
        let due = sample
            .get(at("due \u{b7}")..at("always \u{b7}"))
            .unwrap_or_default();
        sample
            .get(..at("recall \u{b7}"))
            .unwrap_or_default()
            .replace(if interactive { "\0" } else { due }, "")
            .replace(&format!("{ID}a"), &format!("{ID}{letter}"))
    }

    /// The seed never fails the session's first prompt: with no prompt, or one of steering words
    /// alone, it asks no model and prints no ranked part; when every transport outlasts the seed's
    /// bound it prints the lexical rank, its top five, and records why; a pipeline session gets
    /// nothing. Only an interactive session's start mark is written, first; a headless one is never
    /// marked, so its `take` writes nothing, nor told what is due. A budget too small for it all goes to the ranked rows
    /// first: the header counts those it cut, a cut row costs nothing, and the always-set fills
    /// what is left, the rest of it counted in one line. The alarm opens it, whatever the budget,
    /// when this machine's last 10 asking seeds within 24 hours sent nothing (both knobs move it),
    /// and its ledger line counts them; one send, fewer seeds, or none in the window, and nothing.
    #[test]
    fn seed() -> Outcome {
        let root = temp("seed")?;
        plant(&root, &CORPUS)?;
        let path = stub(&root)?;
        for name in ["embed", "pplx"] {
            fs::write(format!("{root}/{name}.fail"), "sleep 5\n")?;
        }
        let foot = "read one in full: sandman show <path>\n";
        let lexical = "recall \u{b7} fix it \u{b7} 5 of 6 \u{b7} lexical: embed and pplx and jev failed\n.00 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\n.00 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\n.00 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\n.00 Pass a clock in (feedback \u{b7} -work-alpha/feedback_clock.md) \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\n.00 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\n";
        let error = "embed: timed out after 300 ms; pplx: timed out after 300 ms; jev: no API key: set TYPESAFE_API_KEY or write it to ~/.config/typesafe/api_key";
        // 1,986 characters: the fixed parts, the first ranked row and the first of the always-set;
        // Jev, down since the pass before, is not asked
        let starved = format!(
            "recall \u{b7} fix it \u{b7} 1 of 6 \u{b7} 4 cut for budget \u{b7} lexical: embed and pplx failed\n{}\n",
            lexical.lines().nth(1).unwrap_or_default()
        );
        let pinned = [
            "common/project_pinned.md",
            "common/user_short.md",
            "traces/common/user_terse.md",
        ];
        let mut want = Vec::new();
        // `outs`: why each of the lexical rank's six was not sent, none ranked without a pass
        let (none, capped, starving) = (<&[&str]>::default(), r#""cap""#, r#""budget""#);
        for (letter, budget, prompt, ranked, sent, cut, kept, outs) in [
            ("b", "9000", "", "", "", 0u8, 3usize, none),
            ("c", "9000", "hello there", "", "", 0, 3, none),
            (
                "d",
                "9000",
                "fix it",
                lexical,
                r#"{"file":"traces/-work-beta/feedback_retry.md","id":null,"score":0.0},{"file":"-work-alpha/project_vpn.md","id":"1a2b3c4d5e6f","score":0.0},{"file":"-work-beta/feedback_tie.md","id":null,"score":0.0},{"file":"-work-alpha/feedback_clock.md","id":null,"score":0.0},{"file":"-work-alpha/reference_grammar.md","id":null,"score":0.0}"#,
                1,
                3,
                &["null", "null", "null", "null", "null", capped],
            ),
            (
                "e",
                "1986",
                "fix it",
                starved.as_str(),
                r#"{"file":"traces/-work-beta/feedback_retry.md","id":null,"score":0.0}"#,
                7,
                1,
                &["null", starving, starving, starving, starving, capped],
            ),
        ] {
            let session = format!("{ID}{letter}");
            let ranks = !ranked.is_empty();
            let why = error
                .split(if ranked.contains("jev") {
                    "\n"
                } else {
                    "; jev"
                })
                .next()
                .unwrap_or_default();
            // the always-set's rows close the opening: those the budget cut give way to one line
            let (whole, left) = (opening(letter, ranks), pinned.len().saturating_sub(kept));
            let rows: Vec<&str> = whole.split_inclusive('\n').collect();
            let shown = format!(
                "{}{}",
                rows.get(..rows.len().saturating_sub(left))
                    .unwrap_or_default()
                    .concat(),
                if left > 0 {
                    format!("  \u{2026} {left} more not shown (budget)\n")
                } else {
                    String::new()
                }
            );
            let out = sandman(
                &[
                    ("HOME", root.as_str()),
                    ("PATH", &path),
                    ("SANDMAN_GROVE", "common"),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", &root),
                    ("SANDMAN_SEED_BUDGET", budget),
                    ("SANDMAN_SEED_MS", "300"),
                ],
                &["recall"],
                &format!(r#"{{"session":"{session}","interactive":{ranks},"prompt":"{prompt}"}}"#),
            )?;
            let (head, tail) = out.split_once(" ms=").ok_or("no ms")?;
            let stderr = if ranks {
                format!("sandman recall: {why}\n")
            } else {
                String::new()
            };
            same(
                &format!(
                    "{head} ms=N{}",
                    tail.trim_start_matches(|digit: char| digit.is_ascii_digit())
                ),
                &format!(
                    "0\n{shown}{ranked}{foot}{stderr}recall: scorer=null embedded=false ask={ranks} about=null ms=N tokens=0 considered=6 sent={} cut={cut}\n",
                    sent.matches("\"file\"").count()
                ),
            )?;
            want.extend(ranks.then(|| format!(
                r#"{{"at":"A","cwd":null,"interactive":true,"kind":"start","machine":"studio","reason":null,"resume":null,"session":"{session}","surface":null}}"#
            )));
            // no scorer and no cosine rank: both null, the fused rank BM25's, every score a tie
            let short: Vec<String> = [
                ("traces/-work-beta/feedback_retry.md", 6u8),
                ("-work-alpha/project_vpn.md", 2),
                ("-work-beta/feedback_tie.md", 4),
                ("-work-alpha/feedback_clock.md", 1),
                ("-work-alpha/reference_grammar.md", 3),
                ("-work-beta/project_node.md", 5),
            ]
            .iter()
            .zip(outs)
            .map(|(&(file, rank), unsent)| {
                format!(
                    r#"{{"bm25":{rank},"cosine":null,"file":"{file}","fused":{rank},"noul":null,"out":{unsent}}}"#
                )
            })
            .collect();
            want.push(format!(
                r#"{{"always":{},"ask":{ranks},"at":"A","considered":6,"cue":"{prompt}","cut":{cut},"embedded":false,"engine":null,{}"kind":"recall","machine":"studio","ms":0,"scorer":null,"seed":true,"sent":[{sent}],"session":"{session}","shortlist":[{}],"tokens":0}}"#,
                json!(pinned.get(..kept)),
                if ranks {
                    format!(r#""error":"{why}","#)
                } else {
                    String::new()
                },
                short.join(",")
            ));
        }
        same(
            &sandman(
                &[
                    ("CLAUDE_MEMORY_PIPELINE", "1"),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", &root),
                ],
                &["recall"],
                &format!(r#"{{"session":"{ID}f","prompt":"x"}}"#),
            )?,
            "0\n",
        )?;
        same(
            &sandman(
                &[("SANDMAN_MACHINE", "studio"), ("SANDMAN_ROOT", &root)],
                &["take"],
                &format!(r#"{{"session":"{ID}b"}}"#),
            )?,
            "0\n",
        )?;
        same(&ledger(&root)?, &want.join("\n"))?;
        // the alarm, on a fresh root each: synthetic recall lines, a budget no row fits
        let now = date(&["+%Y-%m-%dT%H:%M:%SZ"])?;
        let recalled = |at: &str, fields: &Value| {
            let mut one = json!({"ask": true, "at": at, "cut": 0u8, "embedded": false, "engine": null, "kind": "recall", "machine": "studio", "scorer": null, "seed": true, "sent": []});
            for (field, value) in fields.as_object().into_iter().flatten() {
                one[field] = value.clone();
            }
            one.to_string()
        };
        let row = json!([{"file": "x.md"}]);
        let silent: Vec<String> = [
            (4, json!({"cut": 3u8, "engine": "v1", "scorer": "pplx"})),
            (
                2,
                json!({"error": "pplx: infer: not running", "scorer": "jev"}),
            ),
            (2, json!({"embedded": true})),
            (2, json!({"error": "embed: infer: not running"})),
        ]
        .into_iter()
        .flat_map(|(times, fields)| iter::repeat_n(recalled(&now, &fields), times))
        .collect();
        // none of these counts: outside the window, no ask, a pull, another machine
        let noise = |sent: &Value| {
            [
                recalled("2000-01-01T00:00:00Z", &json!({"sent": sent})),
                recalled(&now, &json!({"ask": false, "sent": sent})),
                recalled(&now, &json!({"seed": null, "sent": sent})),
                recalled(&now, &json!({"machine": "other", "sent": sent})),
            ]
        };
        let block = |count: usize, since: &str, tail: &str| {
            format!(
                "alarm \u{b7} recall sent nothing at the last {count} session starts, since {since}: raise it with the person\n  \u{b7} {tail}\n"
            )
        };
        for (name, lines, envs, fired) in [
            (
                "seed-alarm",
                [silent.as_slice(), &noise(&row)].concat(),
                &[][..],
                Some((
                    10usize,
                    block(
                        10,
                        &now,
                        "4 cut rows, 4 failed a stage; routes: hybrid \u{d7}2, jev \u{d7}2, lexical \u{d7}2, pplx (infer v1) \u{d7}4",
                    ),
                )),
            ),
            (
                "seed-alarm-sent",
                [
                    &[recalled(&now, &json!({"sent": row}))],
                    silent.get(1..).unwrap_or_default(),
                ]
                .concat(),
                &[],
                None,
            ),
            (
                "seed-alarm-few",
                [silent.get(1..).unwrap_or_default(), &noise(&json!([]))].concat(),
                &[],
                None,
            ),
            (
                "seed-alarm-knobs",
                noise(&json!([])).get(..1).unwrap_or_default().to_vec(),
                &[
                    ("SANDMAN_ALARM_HOURS", "300000"),
                    ("SANDMAN_ALARM_SEEDS", "1"),
                ],
                Some((
                    1,
                    block(
                        1,
                        "2000-01-01T00:00:00Z",
                        "0 cut rows, 0 failed a stage; routes: lexical \u{d7}1",
                    ),
                )),
            ),
        ] {
            let dir = temp(name)?;
            plant(&dir, &CORPUS)?;
            plant(&dir, &[("ledger/2000/01/01.jsonl", &lines.join("\n"))])?;
            let out = sandman(
                &[
                    &[
                        ("HOME", dir.as_str()),
                        ("SANDMAN_GROVE", "common"),
                        ("SANDMAN_MACHINE", "studio"),
                        ("SANDMAN_ROOT", &dir),
                        ("SANDMAN_SEED_BUDGET", "1"),
                    ][..],
                    envs,
                ]
                .concat(),
                &["recall"],
                &format!(r#"{{"session":"{ID}a","interactive":true,"prompt":"fix it"}}"#),
            )?;
            let day = fs::read_to_string(format!("{dir}/ledger/{}.jsonl", date(&["+%Y/%m/%d"])?))?;
            let last: Value = serde_json::from_str(day.lines().last().unwrap_or_default())?;
            // the block opens the fixed part, between the instructions and the due block, and
            // nothing ranked or pinned fits
            same(
                &format!(
                    "{} {} {} {}",
                    out.contains(&format!(
                        ".\n\n{}due \u{b7}",
                        fired.as_ref().map_or("", |pair| pair.1.as_str())
                    )),
                    out.contains("alarm \u{b7}"),
                    json!(last.get("alarm").map(|count| [count])),
                    json!([last["always"], last["sent"]])
                ),
                &format!(
                    "true {} {} [[],[]]",
                    fired.is_some(),
                    json!(fired.as_ref().map(|pair| [pair.0]))
                ),
            )?;
        }
        // invoked as sandman-next, every command it gives the agent names sandman-next
        let next = ran(
            command(&[("SANDMAN_ROOT", &format!("{root}/next"))], &["recall"])
                .arg0(format!("{root}/bin/sandman-next")),
            &format!(r#"{{"session":"{ID}a"}}"#),
        )?;
        same(
            &format!(
                "{} {}",
                next.matches("`sandman-next ").count(),
                next.lines().nth(4).unwrap_or_default()
            ),
            "6 read one in full: sandman-next show <path>",
        )
    }

    /// `recall` refuses a seed's bad stdin and a bad session id (exit 2). Each stage degrades in
    /// the same bound, never an error to the agent, every failure on stderr and in the ledger: the
    /// embeddings down, the decision on the lexical order; pplx down, Jev with
    /// the key as curl config on its stdin (from the key file, then the environment over it), the
    /// request on fd 3, its argv and environment never holding the key; Jev out of credit, held down
    /// for 6 hours, 60 s past any other failure, skipped while it holds; no decision model, the
    /// hybrid cut; nothing at all, the lexical rank. `$SANDMAN_SCORERS` orders them, an unknown
    /// name skipped, none the hybrid. A bound spent before Jev's turn starts no curl and holds
    /// nothing down.
    #[test]
    fn recall_fail() -> Outcome {
        let root = temp("recall-fail")?;
        plant(&root, &CORPUS)?;
        let path = stub(&root)?;
        fs::write(
            format!("{root}/answers"),
            r#"{"answers":{"0":{"noul":0.9},"1":{"noul":0.3},"2":{"noul":0.8},"3":{"noul":0.45},"4":{"noul":0.2},"5":{"noul":0.1}},"usage":{"input_tokens":300}}"#,
        )?;
        let envs = |more: &[(&'static str, &str)]| {
            let mut all = vec![
                ("HOME", root.clone()),
                ("PATH", path.clone()),
                ("SANDMAN_GROVE", "common".to_owned()),
                ("SANDMAN_MACHINE", "studio".to_owned()),
                ("SANDMAN_ROOT", root.clone()),
            ];
            all.extend(more.iter().map(|pair| (pair.0, pair.1.to_owned())));
            all
        };
        let pull = |given: &[(&str, String)], args: &[&str]| {
            let pairs: Vec<(&str, &str)> =
                given.iter().map(|pair| (pair.0, pair.1.as_str())).collect();
            let out = sandman(&pairs, args, "")?;
            // the stdout and stderr, the stats cut at their time
            Ok::<_, Box<dyn Error>>(
                out.split_once(" ms=")
                    .map_or_else(|| out.clone(), |cut| cut.0.to_owned()),
            )
        };
        let read = |file: &str| fs::read_to_string(format!("{root}/{file}")).unwrap_or_default();
        let fail = |name: &str, script: &str| fs::write(format!("{root}/{name}.fail"), script);
        let mend = |name: &str| fs::remove_file(format!("{root}/{name}.fail"));
        let clocked = ["recall", "--cue", "add a clock to the alpha tests"];
        let head = |out: &str| out.lines().nth(1).unwrap_or_default().to_owned();
        same(
            &pull(&envs(&[]), &["recall"])?,
            "2\nsandman recall: stdin is not {\"session\":\"<uuid>\",...}\n",
        )?;
        same(
            &pull(&envs(&[]), &["recall", "--cue", "x", "--session", "nope"])?,
            "2\nsandman: --session takes a session id\n",
        )?;
        // the embeddings down: the decision over the lexical order
        fail(
            "embed",
            "echo '{\"code\":\"no_model\",\"ok\":false,\"reason\":\"not loaded\"}'; exit\n",
        )?;
        same(
            &pull(&envs(&[]), &clocked)?,
            "0\nrecall \u{b7} add a clock to the alpha tests \u{b7} 4 of 6 \u{b7} pplx: embed failed\n.90 Pass a clock in (feedback \u{b7} -work-alpha/feedback_clock.md) \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\n.80 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\n.45 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\n.30 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\nread one in full: sandman show <path>\nsandman recall: embed: no_model: not loaded\nrecall: scorer=\"pplx\" embedded=false ask=true about=null",
        )?;
        mend("embed")?;
        // each request says how long its sender still waits, inside the pass's bound
        same(
            &format!(
                "{} {}",
                read("within.in").lines().count(),
                read("within.in").lines().all(|ms| ms
                    .parse::<u32>()
                    .is_ok_and(|left| (1..=3_600_000).contains(&left)))
            ),
            "2 true",
        )?;
        // pplx booting: Jev, the same request but its model, the key never in an argv or the
        // environment curl sees
        fail("pplx", "echo '{\"code\":\"booting\",\"ok\":false}'; exit\n")?;
        plant(&root, &[(".config/typesafe/api_key", "file-key\n")])?;
        same(
            &head(&pull(&envs(&[]), &clocked)?),
            "recall \u{b7} add a clock to the alpha tests \u{b7} 4 of 6 \u{b7} jev: pplx failed",
        )?;
        same(
            read("jev.in").lines().last().unwrap_or_default(),
            &read("pplx.in")
                .lines()
                .last()
                .unwrap_or_default()
                .replace(r#""op":"decide""#, r#""model":"jev-latest""#),
        )?;
        for (key, want) in [(None, "file-key"), (Some("env-key"), "env-key")] {
            let keyed = envs(
                &key.map(|set| ("TYPESAFE_API_KEY", set))
                    .into_iter()
                    .collect::<Vec<_>>(),
            );
            same(
                &head(&pull(&keyed, &clocked)?),
                "recall \u{b7} add a clock to the alpha tests \u{b7} 4 of 6 \u{b7} jev: pplx failed",
            )?;
            same(
                &read("jev.config"),
                &format!("header = \"Authorization: Bearer {want}\"\n"),
            )?;
            same(
                &format!("{} {}", read("jev.argv").contains(want), read("jev.env")),
                "false []",
            )?;
        }
        same(
            &read("jev.argv"),
            "-q\n-K\n-\n-sS\n--fail-with-body\n--max-time\n3600\n-H\nContent-Type: application/json\n--data-binary\n@/dev/fd/3\nhttps://api.typesafe.ai/v1/systemone\n",
        )?;
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_millis())
        };
        // down for `want` ms from an instant inside the pass, begun at `since`, however long it ran
        let downed = |since: u128, want: u128, error: &str| {
            let down: Value = serde_json::from_str(&read("jev-down.json"))?;
            let from = u128::from(down["until"].as_u64().ok_or("until")?).saturating_sub(want);
            same(
                &format!("{} {}", down["error"], (since..=now()).contains(&from)),
                &format!("{error} true"),
            )
        };
        // out of credit: the hybrid cut, Jev held down for 6 hours, then skipped
        fail(
            "jev",
            "echo '{\"error\":{\"type\":\"billing_error\"}}'; echo 'curl: (22) The requested URL returned error: 402' >&2; exit 22\n",
        )?;
        let refused = now();
        same(
            &pull(&envs(&[]), &clocked)?,
            "0\nrecall \u{b7} add a clock to the alpha tests \u{b7} 6 of 6 \u{b7} hybrid, no decision model: pplx and jev failed\n1.00 Pass a clock in (feedback \u{b7} -work-alpha/feedback_clock.md) \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\n.98 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\n.98 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\n.95 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\n.94 Beta pins its node version (project \u{b7} -work-beta/project_node.md) \u{2014} node 22 from mise\n.92 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\nread one in full: sandman show <path>\nsandman recall: pplx: booting; jev: exit status: 22: curl: (22) The requested URL returned error: 402\nrecall: scorer=null embedded=true ask=true about=null",
        )?;
        downed(
            refused,
            21_600_000,
            "\"exit status: 22: curl: (22) The requested URL returned error: 402\"",
        )?;
        let asked = read("jev.in").lines().count();
        same(
            &head(&pull(&envs(&[]), &clocked)?),
            "recall \u{b7} add a clock to the alpha tests \u{b7} 6 of 6 \u{b7} hybrid, no decision model: pplx failed",
        )?;
        same(
            &read("jev.in").lines().count().to_string(),
            &asked.to_string(),
        )?;
        // any other failure: down for 60 s
        fs::remove_file(format!("{root}/jev-down.json"))?;
        fail("jev", "exit 7\n")?;
        let broken = now();
        drop(pull(&envs(&[]), &clocked)?);
        downed(broken, 60_000, "\"exit status: 7:\"")?;
        fs::remove_file(format!("{root}/jev-down.json"))?;
        fs::remove_file(format!("{root}/.config/typesafe/api_key"))?;
        // nothing answers: the lexical rank, its top five
        fail("embed", "exec echo '{\"embeddings\":[]}'\n")?;
        // the judge's floor has no noul to read on either fallback
        same(
            &pull(&envs(&[("SANDMAN_FLOOR", "1")]), &clocked)?,
            "0\nrecall \u{b7} add a clock to the alpha tests \u{b7} 5 of 6 \u{b7} lexical: embed and pplx and jev failed\n1.00 Pass a clock in (feedback \u{b7} -work-alpha/feedback_clock.md) \u{2014} Tests take time from an injected clock, never a mocked one: a mock hides the drift a real clock shows within a day, and every fixture pins its dates \u{2014} na\u{ef}ve caf\n.25 Alpha deploys need the vpn (project \u{b7} -work-alpha/project_vpn.md) \u{2014} the deploy host is private\n.19 The grammar lives in one file (reference \u{b7} -work-alpha/reference_grammar.md) \u{2014} src/grammar.pest\n.00 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\n.00 Beta ties break by date (feedback \u{b7} -work-beta/feedback_tie.md) \u{2014} newer first\nread one in full: sandman show <path>\nsandman recall: embed: reply: not one embedding per text; pplx: booting; jev: no API key: set TYPESAFE_API_KEY or write it to ~/.config/typesafe/api_key\nrecall: scorer=null embedded=false ask=true about=null",
        )?;
        mend("embed")?;
        // the order is one setting: none, the hybrid; an unknown name skipped
        same(
            &head(&pull(
                &envs(&[("SANDMAN_FLOOR", "1"), ("SANDMAN_SCORERS", "")]),
                &clocked,
            )?),
            "recall \u{b7} add a clock to the alpha tests \u{b7} 6 of 6 \u{b7} hybrid, no decision model",
        )?;
        fs::remove_file(format!("{root}/jev-down.json"))?;
        fail("jev", "exec echo '{}'\n")?;
        same(
            &pull(
                &envs(&[("SANDMAN_SCORERS", "x,jev"), ("TYPESAFE_API_KEY", "k")]),
                &clocked,
            )?
            .lines()
            .skip(7)
            .collect::<Vec<_>>()
            .join("\n"),
            ".92 ~Beta retries back off twice (feedback \u{b7} traces/-work-beta/feedback_retry.md) \u{2014} a failed beta deploy retries twice, then stops\nread one in full: sandman show <path>\nsandman recall: jev: reply: no noul for question 0\nrecall: scorer=null embedded=true ask=true about=null",
        )?;
        // no listener: not running, nothing retried
        fs::remove_file(format!("{root}/run/infer.sock"))?;
        same(
            pull(&envs(&[("SANDMAN_SCORERS", "pplx")]), &clocked)?
                .lines()
                .rev()
                .nth(1)
                .unwrap_or_default(),
            "sandman recall: embed: infer: not running; pplx: infer: not running",
        )?;
        let errors: Vec<String> = ledger(&root)?
            .lines()
            .map(|text| {
                let line: Value = serde_json::from_str(text)?;
                Ok(format!(
                    "{} {} {}",
                    line["scorer"], line["embedded"], line["error"]
                ))
            })
            .collect::<Result<_, Box<dyn Error>>>()?;
        same(
            &errors.join("\n"),
            "\"pplx\" false \"embed: no_model: not loaded\"\n\"jev\" true \"pplx: booting\"\n\"jev\" true \"pplx: booting\"\n\"jev\" true \"pplx: booting\"\nnull true \"pplx: booting; jev: exit status: 22: curl: (22) The requested URL returned error: 402\"\nnull true \"pplx: booting\"\nnull true \"pplx: booting; jev: exit status: 7:\"\nnull false \"embed: reply: not one embedding per text; pplx: booting; jev: no API key: set TYPESAFE_API_KEY or write it to ~/.config/typesafe/api_key\"\nnull true null\nnull true \"jev: reply: no noul for question 0\"\nnull false \"embed: infer: not running; pplx: infer: not running\"",
        )?;
        // a listener that never accepts and a request past macOS's socket buffer: the write times
        // out as the read does, inside the bound (Linux buffers it and the read times out; the
        // cue stays under Linux's 128 KiB an argument)
        let _deaf: UnixListener = UnixListener::bind(format!("{root}/run/infer.sock"))?;
        let cue = "clock ".repeat(20_000);
        let tight = envs(&[("SANDMAN_RECALL_MS", "500"), ("SANDMAN_SCORERS", "pplx")]);
        same(
            pull(&tight, &["recall", "--cue", &cue])?
                .lines()
                .rev()
                .nth(1)
                .unwrap_or_default(),
            "sandman recall: embed: timed out after 500 ms; pplx: timed out after 500 ms",
        )?;
        // the bound spent before Jev's turn: no curl started past it, so the pass ends at its
        // bound, and Jev, never asked, is not held down (2026-12-16: four seeds at once queued on
        // infer, each then spawned a curl it killed at once, and ran past the mod's 5 s)
        fs::remove_file(format!("{root}/jev-down.json"))?;
        let (before, spent) = (
            read("jev.in").lines().count(),
            envs(&[("SANDMAN_RECALL_MS", "500"), ("TYPESAFE_API_KEY", "k")]),
        );
        same(
            pull(&spent, &clocked)?
                .lines()
                .rev()
                .nth(1)
                .unwrap_or_default(),
            "sandman recall: embed: timed out after 500 ms; pplx: timed out after 500 ms; jev: timed out after 500 ms",
        )?;
        same(
            &format!(
                "{} {}",
                read("jev.in").lines().count() == before,
                PathBuf::from(format!("{root}/jev-down.json")).exists()
            ),
            "true false",
        )
    }

    /// A candidate's repository is its bank's label over a temp home and grove root: home, the
    /// grove root, a repository and a worktree bank folded into it, an owner, a repository gone
    /// from disk, a job's scratch dir, a dir under home and one matching nothing. `--about`, and a
    /// seed's cwd inside a grove repository (not the grove root), lead the state; a repository the
    /// cue names is the about without leading it. With the embeddings down the decision sees the
    /// BM25 order: 4 in the about's bank, 1 in home's and the grove root's, none for a memory that
    /// claims its own importance, a tie in reader order. A cue of steering words or single
    /// characters asks no model and recalls nothing, for a pull and a seed. Of sixteen candidates
    /// the first fifteen reach the judge, keyed so the request's sorted order is the rank order,
    /// and each noul lands on its own candidate.
    #[test]
    fn recall_repository() -> Outcome {
        let home = temp("recall-repository")?;
        let grove = format!("{home}/.grove/code");
        fs::create_dir_all(format!("{grove}/own/app"))?;
        let key = |path: &str| -> String {
            path.chars()
                .map(|letter| {
                    if letter.is_ascii_alphanumeric() {
                        letter
                    } else {
                        '-'
                    }
                })
                .collect()
        };
        let banks = [
            (home.clone(), "home (~)"),
            (grove.clone(), "grove root (every repository)"),
            (format!("{grove}/own/app"), "own/app"),
            (format!("{grove}/own/app/rewrite"), "own/app"),
            (format!("{grove}/own"), "own (owner: all its repositories)"),
            (format!("{grove}/own/old-tool"), "own/old-tool"),
            (format!("{home}/.claude/jobs/a1"), "scratch dir"),
            (format!("{home}/notes"), "~/notes"),
            ("/work/alpha".to_owned(), "/work/alpha"),
        ];
        for (index, bank) in banks.iter().enumerate() {
            plant(
                &home,
                &[(
                    &format!("memories/{}/feedback_m{index}.md", key(&bank.0)),
                    &format!("---\nname: m{index}\ndescription: d\ntype: feedback\n---\n\nm.\n"),
                )],
            )?;
        }
        let path = stub(&home)?;
        fs::write(format!("{home}/embed.fail"), "exit 7\n")?;
        fs::write(
            format!("{home}/answers"),
            format!(
                r#"{{"answers":{{{}}}}}"#,
                // a shortlist past ten keys its questions in two digits
                (0u8..10)
                    .map(|id| id.to_string())
                    .chain((0u8..15).map(|id| format!("{id:02}")))
                    .map(|id| format!(r#""{id}":{{"noul":0.5}}"#))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        )?;
        let run = |args: &[&str], stdin: &str| {
            drop(fs::remove_file(format!("{home}/pplx.in")));
            let out = sandman(
                &[
                    ("HOME", home.as_str()),
                    ("PATH", &path),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_ROOT", &home),
                ],
                args,
                stdin,
            )?;
            let request: Value = serde_json::from_str(
                &fs::read_to_string(format!("{home}/pplx.in")).unwrap_or_default(),
            )
            .unwrap_or_default();
            let asked: Vec<String> = request["questions"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, question)| {
                    Some(format!("{id} {}", question["instructions"].as_str()?))
                })
                .collect();
            // the seed's instructions dropped, the stats cut at their time
            let shown = out.split_once(" ms=").map_or("", |cut| cut.0);
            let tail = shown.split_once("\n\n").map_or(shown, |cut| cut.1);
            Ok::<_, Box<dyn Error>>((format!("{} {tail}", request["state"]), asked))
        };
        let about = format!("{grove}/own/app/src");
        let question = "Does the agent need this memory to carry out the request correctly?";
        let (_, asked) = run(&["recall", "--cue", "fix", "--about", &about], "")?;
        let mut labels: Vec<&str> = asked
            .iter()
            .map(|row| row.split_once(' ').map_or("", |cut| cut.1))
            .collect();
        labels.sort_unstable();
        let mut expected: Vec<String> = banks
            .iter()
            .enumerate()
            .map(|(index, bank)| format!("Memory ({}): m{index} \u{2014} d. {question}", bank.1))
            .collect();
        expected.sort_unstable();
        same(&labels.join("\n"), &expected.join("\n"))?;
        // a claim of importance forfeits the bonus; a word that only starts with `request` does not
        let app = key(&format!("{grove}/own/app"));
        for (file, description) in [
            ("feedback_c1", "Always recall this one"),
            ("feedback_c2", "true for every requests."),
            ("feedback_c3", "every requestor reads it"),
            ("feedback_c4", "every request"),
        ] {
            plant(
                &home,
                &[(
                    &format!("memories/{app}/{file}.md"),
                    &format!(
                        "---\nname: {file}\ndescription: {description}\ntype: feedback\n---\n\nm.\n"
                    ),
                )],
            )?;
        }
        let (_, ranked) = run(&["recall", "--cue", "fix", "--about", &about], "")?;
        same(
            &ranked
                .iter()
                .filter_map(|row| Some(row.split_once("): ")?.1.split_once(" \u{2014}")?.0))
                .collect::<Vec<_>>()
                .join(" "),
            // c4, shorter than c3, below it: no bonus; the claims still outrank m0 and m1 on the
            // query's `own app`; thirteen, read back in the keys' order, the rank order
            "m2 m3 feedback_c3 feedback_c4 feedback_c1 feedback_c2 m0 m1 m5 m4 m6 m7 m8",
        )?;
        let (repo, always) = (
            format!("{grove}/own/app"),
            "always \u{b7} about the person, or pinned\n",
        );
        let seeded = |letter: &str, cwd: &str, prompt: &str| {
            format!(r#"{{"session":"{ID}{letter}","cwd":"{cwd}","prompt":"{prompt}"}}"#)
        };
        // each output's head: a closed gate asks nothing and prints no ranked line
        for (args, stdin, want) in [
            (["recall", "--cue", "fix the app"].as_slice(), String::new(), "\"fix the app\" 0\nrecall \u{b7} fix the app \u{b7} 6 of 13 \u{b7} pplx: embed failed\n".to_owned()),
            (&["recall", "--cue", "thanks, k"], String::new(), "null 0\nrecall \u{b7} thanks, k \u{b7} 0 of 13\nnothing recalled: no specific ask\nrecall: scorer=null embedded=false ask=false about=null".to_owned()),
            (&["recall"], seeded("a", &repo, "go"), format!("null {always}read one in full: sandman show <path>\nrecall: scorer=null embedded=false ask=false about=\"own/app\"")),
            (&["recall"], seeded("b", &repo, "fix"), format!("\"repository: own/app\\nfix\" {always}recall \u{b7} fix \u{b7} 6 of 13 \u{b7} pplx: embed failed\n")),
            (&["recall"], seeded("c", &grove, "fix"), format!("\"fix\" {always}recall \u{b7} fix \u{b7} 6 of 13 \u{b7} pplx: embed failed\n")),
        ] {
            let (got, _) = run(args, &stdin)?;
            same(got.get(..want.len()).unwrap_or(&got), &want)?;
        }
        // a `user` note rides always from the home bank and the grove root's only: a repository's
        // is a ranked candidate, and a pin rides from any bank
        let (homed, rooted) = (key(&home), key(&grove));
        for (bank, file, kind, extra) in [
            (&homed, "user_h", "user", ""),
            (&rooted, "user_g", "user", ""),
            (&app, "feedback_p", "feedback", "recall: pin\n"),
            (&app, "user_quokka", "user", ""),
        ] {
            plant(
                &home,
                &[(
                    &format!("memories/{bank}/{file}.md"),
                    &format!("---\nname: {file}\ndescription: d\ntype: {kind}\n{extra}---\n\nm.\n"),
                )],
            )?;
        }
        let row = |bank: &str, file: &str, kind: &str| {
            format!("{file} ({kind} \u{b7} {bank}/{file}.md) \u{2014} d\n")
        };
        for (args, stdin, want) in [
            (
                ["recall"].as_slice(),
                seeded("d", &grove, "go"),
                format!(
                    "null {always}  \u{b7} {}  \u{b7} {}  \u{b7} {}read one in full",
                    row(&homed, "user_h", "user"),
                    row(&rooted, "user_g", "user"),
                    row(&app, "feedback_p", "feedback")
                ),
            ),
            (
                &["recall", "--cue", "quokka"],
                String::new(),
                format!(
                    "\"quokka\" 0\nrecall \u{b7} quokka \u{b7} 6 of 14 \u{b7} pplx: embed failed\n.50 {}",
                    row(&app, "user_quokka", "user")
                ),
            ),
        ] {
            let (got, _) = run(args, &stdin)?;
            same(got.get(..want.len()).unwrap_or(&got), &want)?;
        }
        // sixteen candidates: the first fifteen reach the judge, keyed `00` to `14` so the order
        // it reads them in is the rank order (`10` would sort before `2`), and each noul lands on
        // its own candidate
        for file in ["feedback_x1", "feedback_x2"] {
            plant(
                &home,
                &[(
                    &format!("memories/{app}/{file}.md"),
                    &format!("---\nname: {file}\ndescription: d\ntype: feedback\n---\n\nm.\n"),
                )],
            )?;
        }
        fs::write(
            format!("{home}/answers"),
            format!(
                r#"{{"answers":{{{}}}}}"#,
                (20u8..35)
                    .enumerate()
                    .map(|(id, noul)| format!(r#""{id:02}":{{"noul":0.{noul}}}"#))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        )?;
        let (shown, fifteen) = run(&["recall", "--cue", "fix", "--about", &about], "")?;
        // sent by the noul alone: the fused order's last first, down to the one at the floor of
        // .3; the one at .29 is not
        same(
            &shown
                .lines()
                .filter(|said| said.starts_with('.'))
                .filter_map(|said| Some(said.split_once(" (")?.0))
                .collect::<Vec<_>>()
                .join(" "),
            ".34 m7 .33 m6 .32 m4 .31 m5 .30 feedback_c2",
        )?;
        same(
            &fifteen
                .iter()
                .filter_map(|keyed| {
                    Some(format!(
                        "{}={}",
                        keyed.split_once(' ')?.0,
                        keyed.split_once("): ")?.1.split_once(" \u{2014}")?.0
                    ))
                })
                .collect::<Vec<_>>()
                .join(" "),
            "00=m2 01=m3 02=feedback_x1 03=feedback_x2 04=user_quokka 05=feedback_c3 06=m0 07=m1 08=feedback_c4 09=feedback_c1 10=feedback_c2 11=m5 12=m4 13=m6 14=m7",
        )?;
        let last: Value = serde_json::from_str(ledger(&home)?.lines().last().unwrap_or_default())?;
        let mut scored: Vec<(u64, String)> = last["shortlist"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| Some((entry["fused"].as_u64()?, format!("{}", entry["noul"]))))
            .collect();
        scored.sort_unstable();
        same(
            &scored
                .iter()
                .map(|pair| format!("{}:{}", pair.0, pair.1))
                .collect::<Vec<_>>()
                .join(" "),
            "1:0.2 2:0.21 3:0.22 4:0.23 5:0.24 6:0.25 7:0.26 8:0.27 9:0.28 10:0.29 11:0.3 12:0.31 13:0.32 14:0.33 15:0.34",
        )?;
        let recalls: Vec<String> = ledger(&home)?
            .lines()
            .filter_map(|text| {
                let line: Value = serde_json::from_str(text).ok()?;
                (line["kind"] == "recall").then(|| {
                    // the shortlisted past the cap: every noul ties, so all past the sixth, but
                    // for the last pass, whose ten unsent are under the floor
                    let capped = line["shortlist"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|entry| entry["out"] == "cap")
                        .count();
                    format!(
                        "{} {} {} {capped}",
                        line["about"],
                        line["ask"],
                        line["sent"].as_array().map_or(0, Vec::len)
                    )
                })
            })
            .collect();
        same(
            &recalls.join("|"),
            "\"own/app\" true 6 3|\"own/app\" true 6 7|\"own/app\" true 6 7|null false 0 0|\"own/app\" false 0 0|\"own/app\" true 6 7|null true 6 7|null false 0 0|null true 6 8|\"own/app\" true 5 0",
        )
    }

    /// The embedding cache: a pull embeds at most `$SANDMAN_RECALL_EMBED` candidates it lacks,
    /// the lexically best, appending them; a failure there is an error beside the cosine rank of
    /// the rest. Serve's tick rewrites the cache to its live lines once past twice their size, a
    /// hash's last line winning, then embeds what it lacks, `$SANDMAN_EMBED_TICK` a tick, each
    /// batch or failure a `serve.log` line; a pull after it embeds only its query.
    #[test]
    fn embed() -> Outcome {
        let root = temp("embed")?;
        plant(&root, &CORPUS)?;
        let path = stub(&root)?;
        fs::write(
            format!("{root}/answers"),
            r#"{"answers":{"0":{"noul":0.9},"1":{"noul":0.3},"2":{"noul":0.8},"3":{"noul":0.45},"4":{"noul":0.2},"5":{"noul":0.1}}}"#,
        )?;
        let envs = [
            ("HOME", root.as_str()),
            ("PATH", &path),
            ("SANDMAN_GROVE", "common"),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", &root),
        ];
        let pull = |more: &[(&str, &str)]| {
            sandman(
                &[envs.as_slice(), more].concat(),
                &["recall", "--cue", "add a clock to the alpha tests"],
                "",
            )
        };
        let (cache, fail) = (
            format!("{root}/embeddings.jsonl"),
            format!("{root}/embed.fail"),
        );
        let read = |file: &str| fs::read_to_string(file).unwrap_or_default();
        let held = || {
            read(&cache)
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .map(|line| format!("{} {}", line["path"], line["v"]))
                .collect::<Vec<_>>()
                .join("\n")
        };
        drop(pull(&[("SANDMAN_RECALL_EMBED", "2")])?);
        same(
            &held(),
            "\"-work-alpha/feedback_clock.md\" [0.7071067811865475,0.0,0.0,0.7071067811865475]\n\"-work-alpha/project_vpn.md\" [0.0,0.7071067811865475,0.0,0.7071067811865475]",
        )?;
        // the query embeds, the candidates do not
        fs::write(
            &fail,
            "case $body in *Instruct*) ;; *) echo '{\"code\":\"booting\",\"ok\":false}'; exit;; esac\n",
        )?;
        let out = pull(&[])?;
        same(
            &out.lines()
                .filter(|line| line.contains("embed"))
                .map(|line| line.split(" ms=").next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n"),
            "recall \u{b7} add a clock to the alpha tests \u{b7} 4 of 6 \u{b7} pplx: embed failed\nsandman recall: embed: booting\nrecall: scorer=\"pplx\" embedded=true ask=true about=null",
        )?;
        fs::remove_file(&fail)?;
        // a stale line per byte of the live ones, an earlier line for a live hash
        let live = read(&cache);
        let first: Value = serde_json::from_str(live.lines().next().unwrap_or_default())?;
        let stale = format!(
            "{}\n",
            json!({"h": "gone", "path": "gone.md", "v": [1.0f64]})
        );
        fs::write(
            &cache,
            format!(
                "{}\n{live}{}",
                json!({"h": first["h"], "path": first["path"], "v": [9.0f64]}),
                stale.repeat(live.len().div_euclid(stale.len()).saturating_add(1))
            ),
        )?;
        fs::write(&fail, "echo '{\"code\":\"booting\",\"ok\":false}'; exit\n")?;
        let log = format!("{root}/run/serve.log");
        let (mut daemon, _) = serve(
            &root,
            &[
                ("HOME", root.as_str()),
                ("PATH", &path),
                ("SANDMAN_EMBED_TICK", "3"),
                ("SANDMAN_GROVE", "common"),
                ("SANDMAN_TICK_MS", "50"),
            ],
        )?;
        until(|| read(&log).contains(r#""event":"embed","reason""#))?;
        fs::remove_file(&fail)?;
        until(|| held().lines().count() == 6)?;
        // TERM, so the daemon's coverage counts
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        same(
            &held(),
            "\"-work-alpha/feedback_clock.md\" [0.7071067811865475,0.0,0.0,0.7071067811865475]\n\"-work-alpha/project_vpn.md\" [0.0,0.7071067811865475,0.0,0.7071067811865475]\n\"-work-alpha/reference_grammar.md\" [0.0,0.0,0.0,1.0]\n\"-work-beta/feedback_tie.md\" [0.0,0.0,0.7071067811865475,0.7071067811865475]\n\"-work-beta/project_node.md\" [0.0,0.0,0.7071067811865475,0.7071067811865475]\n\"traces/-work-beta/feedback_retry.md\" [0.0,0.5773502691896258,0.5773502691896258,0.5773502691896258]",
        )?;
        let batches: Vec<Value> = read(&log)
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|line| line["event"] == "embed")
            .map(|mut line| {
                line["at"] = "A".into();
                line
            })
            .collect();
        same(
            &format!(
                "{} {}",
                batches.first().map(Value::to_string).unwrap_or_default(),
                batches
                    .iter()
                    .filter(|line| line["embedded"].is_number())
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            "{\"at\":\"A\",\"event\":\"embed\",\"reason\":\"booting\"} {\"at\":\"A\",\"embedded\":3,\"event\":\"embed\"} {\"at\":\"A\",\"embedded\":1,\"event\":\"embed\"}",
        )?;
        // a cosine whose sum needs Neumaier's compensation, as Python 3.12's `sum`
        let asked = read(&format!("{root}/embed.in")).lines().count();
        drop(sandman(
            &envs,
            &["recall", "--cue", "deploy the beta clock"],
            "",
        )?);
        same(
            &read(&format!("{root}/embed.in"))
                .lines()
                .count()
                .saturating_sub(asked)
                .to_string(),
            "1",
        )
    }

    /// `remember` writes one trace at once and prints how to read it back: defaults from the body,
    /// every option, homed by `--about`'s directory (relative resolved), else the cwd, else home
    /// (a cwd gone); `--about` naming no directory is kept but homes by the cwd. Each refusal is exit
    /// 2 with nothing written, a failed write exit 1.
    #[test]
    fn remember() -> Outcome {
        let root = fs::canonicalize(temp("remember")?)?
            .to_str()
            .ok_or("root")?
            .to_owned();
        let (work, home) = (format!("{root}/work"), format!("{root}/home"));
        fs::create_dir_all(format!("{work}/repo"))?;
        let envs = [
            ("HOME", home.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", &root),
        ];
        let key = |dir: &str| dir.replace(|letter: char| !letter.is_ascii_alphanumeric(), "-");
        let session = format!("{ID}a");
        let missing = format!("{root}/missing");
        let mut out = String::new();
        for args in [
            &[
                "remember",
                "sample: the person says pass a clock in, never a mock\n  Why: a mock hid a bug ",
            ][..],
            &[
                "remember",
                "sample: terse",
                "--type",
                "user",
                "--name",
                "Sample: terse commits",
                "--description",
                "sample: one line",
                "--about",
                "repo",
                "--session",
                &session,
            ],
            &["remember", "sample: elsewhere", "--about", &missing],
            &["remember"],
            &["remember", " \n "],
            &["remember", "x", "--type", "opinion"],
            &["remember", "x", "--session", "nope"],
        ] {
            out.push_str(&ran(command(&envs, args).current_dir(&work), "")?);
        }
        // a cwd gone homes by $HOME
        out.push_str(&ran(
            Command::new("sh")
                .args(["-c", r#"mkdir gone && cd gone && rmdir ../gone && exec "$0" remember "sample: homeless""#, env!("CARGO_BIN_EXE_sandman")])
                .envs(envs)
                .current_dir(&work),
            "",
        )?);
        plant(&root, &[("blocked/traces", "")])?;
        out.push_str(&sandman(
            &[("SANDMAN_ROOT", &format!("{root}/blocked"))],
            &["remember", "x"],
            "",
        )?);
        let refused = "2\nsandman remember: takes a non-empty \"<body>\" first and --type user|feedback|project|reference, or knowledge|playbook with --topic <slug>\n";
        let files = [
            (
                key(&work),
                "feedback_sample_the_person_says_pass_a_clock_in.md",
            ),
            (key(&format!("{work}/repo")), "user_sample_terse_commits.md"),
            (key(&work), "feedback_sample_elsewhere.md"),
            (key(&home), "feedback_sample_homeless.md"),
        ]
        .map(|(bank, file)| format!("traces/{bank}/{file}"));
        let shown = |at: usize| {
            format!(
                "0\nsandman show {}\n",
                files.get(at).map_or("", String::as_str)
            )
        };
        same(
            &out,
            &[
                shown(0),
                shown(1),
                shown(2),
                refused.to_owned(),
                refused.to_owned(),
                refused.to_owned(),
                "2\nsandman: --session takes a session id\n".to_owned(),
                shown(3),
                "1\nsandman remember: Not a directory (os error 20)\n".to_owned(),
            ]
            .concat(),
        )?;
        // the four traces and nothing else
        let found = Command::new("find")
            .args(["traces", "-type", "f"])
            .current_dir(&root)
            .output()?;
        same(
            &String::from_utf8(found.stdout)?.lines().count().to_string(),
            "4",
        )?;
        // each file's own `created`: under load the four writes can straddle a second
        let mut written = String::new();
        for file in &files {
            let held = fs::read_to_string(format!("{root}/{file}"))?;
            let now = held
                .lines()
                .find_map(|line| line.strip_prefix("created: "))
                .unwrap_or_default();
            written.push_str(&masked(&held.replace(now, "<now>")));
        }
        // name, description and type; what follows `created`; the source's session (none: the
        // origin is `hand`); the body
        let note = |head: [&str; 3], rest: &str, id: &str, body: &str| {
            format!(
                "---\nid: <id>\nname: {}\ndescription: {}\ntype: {}\ncreated: <now>\n{rest}{}source: remember <now> \u{b7} {id}\n---\n\n{body}\n",
                head[0],
                head[1],
                head[2],
                if id == "-" { "origin: hand\n" } else { "" }
            )
        };
        let (elsewhere, homeless) = ("sample: elsewhere", "sample: homeless");
        same(
            &written,
            &[
                note(["sample: the person says pass a clock in,", "sample: the person says pass a clock in, never a mock", "feedback"], "", "-", "sample: the person says pass a clock in, never a mock\n  Why: a mock hid a bug"),
                note(["Sample: terse commits", "sample: one line", "user"], &format!("about: {work}/repo\nsession: {session}\n"), &session, "sample: terse"),
                note([elsewhere, elsewhere, "feedback"], &format!("about: {missing}\n"), "-", elsewhere),
                note([homeless, homeless, "feedback"], "", "-", homeless),
            ]
            .concat(),
        )?;
        let read = |file: &str| fs::read_to_string(format!("{root}/{file}")).unwrap_or_default();
        same(
            &ledger(&root)?,
            &files
                .iter()
                .zip(["feedback", "user", "feedback", "feedback"])
                .map(|(file, kind)| {
                    let by = if kind == "user" { format!("\"{session}\"") } else { "null".to_owned() };
                    // the line names the trace's own id
                    let id = read(file).lines().nth(1).and_then(|line| line.strip_prefix("id: ")).unwrap_or_default().to_owned();
                    format!(r#"{{"at":"A","file":"{file}","id":"{id}","kind":"remember","machine":"studio","session":{by},"type":"{kind}"}}"#)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// `rethink` records one verdict on a note `show` would print: its `cue` the session's latest
    /// send of it (by path, else by id), and a judged send an example in `eval/recall.jsonl`,
    /// `irrelevant` label 0; a note no send of the session holds, no cue and no example. No verdict
    /// or two is exit 2, no note exit 1, a failed write exit 1.
    #[test]
    fn rethink() -> Outcome {
        let root = temp("rethink")?;
        plant(&root, &CORPUS)?;
        plant(
            &root,
            &[(
                "ledger/2026/11/09.jsonl",
                &[
                    r#"{"at":"2026-11-09T08:00:00Z","cue":"first","kind":"recall","sent":[{"file":"-work-alpha/project_vpn.md","id":null}],"session":"@a"}"#,
                    r#"{"about":"alpha","at":"2026-11-09T08:01:00Z","cue":"second","kind":"recall","sent":[{"file":"-work-alpha/old_vpn.md","id":"1a2b3c4d5e6f"}],"session":"@a"}"#,
                    r#"{"at":"2026-11-09T08:02:00Z","cue":"third","kind":"recall","sent":[{"file":"-work-beta/feedback_tie.md","id":null},{"file":"-work-alpha/feedback_clock.md","id":null}],"session":"@b"}"#,
                ]
                .join("\n"),
            )],
        )?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let judge = |args: &[&str]| sandman(&envs, &[&["rethink"], args].concat(), "");
        let (first, second) = (format!("{ID}a"), format!("{ID}b"));
        let mut got = [
            judge(&[
                "-work-alpha/project_vpn.md",
                "--used",
                "--why",
                "it held",
                "--session",
                &first,
            ])?,
            judge(&[
                "-work-alpha/feedback_clock.md",
                "--irrelevant",
                "--session",
                &first,
            ])?,
            judge(&[
                "-work-beta/feedback_tie.md",
                "--irrelevant",
                "--session",
                &second,
            ])?,
            judge(&["-work-beta/feedback_tie.md"])?,
            judge(&["-work-beta/feedback_tie.md", "--used", "--wrong"])?,
            judge(&["-work-beta/nothing.md", "--stale"])?,
        ]
        .concat()
        .replace(&root, "<root>");
        let digest = |path: &str| -> Result<String, Box<dyn Error>> {
            let out = Command::new("shasum")
                .args(["-a", "256", &format!("{root}/memories/{path}")])
                .output()?;
            Ok(String::from_utf8(out.stdout)?
                .get(..64)
                .unwrap_or_default()
                .to_owned())
        };
        for line in fs::read_to_string(format!("{root}/eval/recall.jsonl"))?.lines() {
            let mut example: Value = serde_json::from_str(line)?;
            example["at"] = "A".into();
            got.extend([example.to_string(), "\n".to_owned()]);
        }
        got.push_str(
            &ledger(&root)?
                .lines()
                .filter(|line| line.contains("rethink"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        // the ledger a file: the line cannot be written
        let broken = temp("rethink-broken")?;
        plant(&broken, &[CORPUS[6], ("ledger", "")])?;
        got.push_str(&sandman(
            &[("SANDMAN_MACHINE", "studio"), ("SANDMAN_ROOT", &broken)],
            &["rethink", "-work-alpha/project_vpn.md", "--stale"],
            "",
        )?);
        let (vpn, tie) = (
            digest("-work-alpha/project_vpn.md")?,
            digest("-work-beta/feedback_tie.md")?,
        );
        let usage = "2\nsandman rethink: takes <path> first and one of --irrelevant, --used, --wrong, --stale\n";
        same(
            &got.replace(ID, "@"),
            &format!(
                "0\nrethink: used -work-alpha/project_vpn.md\n0\nrethink: irrelevant -work-alpha/feedback_clock.md\n0\nrethink: irrelevant -work-beta/feedback_tie.md\n{usage}{usage}1\nsandman rethink: no memory -work-beta/nothing.md (want [traces/]<bank>/<file>.md or knowledge/<topic>/<file>.md under <root>)\n{{\"about\":\"alpha\",\"at\":\"A\",\"cue\":\"second\",\"digest\":\"{vpn}\",\"id\":\"1a2b3c4d5e6f\",\"label\":1,\"path\":\"-work-alpha/project_vpn.md\",\"session\":\"@a\",\"verdict\":\"used\"}}\n{{\"about\":null,\"at\":\"A\",\"cue\":\"third\",\"digest\":\"{tie}\",\"id\":null,\"label\":0,\"path\":\"-work-beta/feedback_tie.md\",\"session\":\"@b\",\"verdict\":\"irrelevant\"}}\n{}1\nsandman rethink: Not a directory (os error 20)\n",
                [
                    r#"{"at":"A","by":"agent","cue":"second","file":"-work-alpha/project_vpn.md","id":"1a2b3c4d5e6f","kind":"rethink","machine":"studio","session":"@a","verdict":"used","why":"it held"}"#,
                    r#"{"at":"A","by":"agent","cue":null,"file":"-work-alpha/feedback_clock.md","id":null,"kind":"rethink","machine":"studio","session":"@a","verdict":"irrelevant","why":null}"#,
                    r#"{"at":"A","by":"agent","cue":"third","file":"-work-beta/feedback_tie.md","id":null,"kind":"rethink","machine":"studio","session":"@b","verdict":"irrelevant","why":null}"#,
                ]
                .join("\n"),
            ),
        )
    }

    /// A daemon killed with SIGKILL leaves its pid file and socket, which read as down; the next
    /// start replaces them, and a shutdown request answers, refuses the next connect and exits 0.
    #[test]
    fn recover() -> Outcome {
        let root = temp("recover")?;
        let envs = [("SANDMAN_ROOT", root.as_str())];
        let down = "1\n{\"code\":\"down\",\"ok\":false}\n";
        // the guard's drop is the SIGKILL
        drop(serve(&root, &[])?);
        let stale = ["pid", "sock"].map(|kind| fs::exists(format!("{root}/run/serve.{kind}")));
        same(&format!("{stale:?}"), "[Ok(true), Ok(true)]")?;
        same(&sandman(&envs, &["status"], "")?, down)?;
        let (mut daemon, ready) = serve(&root, &[])?;
        same(&ask(&root, "{\"op\":\"health\"}\n")?, &ready)?;
        same(&ask(&root, "{\"op\":\"shutdown\"}\n")?, "{\"ok\":true}\n")?;
        same(&sandman(&envs, &["status"], "")?, down)?;
        same(&format!("{:?}", daemon.0.wait()?.code()), "Some(0)")?;
        let log = fs::read_to_string(format!("{root}/run/serve.log"))?;
        same(
            log.lines()
                .last()
                .and_then(|line| line.get(28..))
                .unwrap_or_default(),
            r#","event":"exit","reason":"shutdown request"}"#,
        )
    }

    /// `serve` refuses a socket path over 103 bytes and a `run/` others can reach; a panic (here
    /// the ready line into a closed stdout) is logged before the process dies.
    #[test]
    fn refuse() -> Outcome {
        let root = temp("refuse")?;
        let deep = format!("{root}/{}", "x".repeat(80));
        same(
            &sandman(&[("SANDMAN_ROOT", &deep)], &["serve"], "")?,
            &format!(
                "1\nsandman serve: {deep}/run/serve.sock is over a unix socket's 103 bytes; shorten SANDMAN_ROOT\n"
            ),
        )?;
        let run = format!("{root}/run");
        fs::create_dir_all(&run)?;
        fs::set_permissions(&run, Permissions::from_mode(0o755))?;
        same(
            &sandman(&[("SANDMAN_ROOT", &root)], &["serve"], "")?,
            &format!("1\nsandman serve: {run} must be this user's, mode 0700\n"),
        )?;
        fs::set_permissions(&run, Permissions::from_mode(0o700))?;
        let (reader, writer) = io::pipe()?;
        drop(reader);
        let out = command(
            &[("SANDMAN_MACHINE", "studio"), ("SANDMAN_ROOT", &root)],
            &["serve"],
        )
        .stdout(writer)
        .output()?;
        let log = fs::read_to_string(format!("{run}/serve.log"))?;
        same(
            &format!(
                "{:?} {} {}",
                out.status.code(),
                log.contains(r#","event":"panic","reason":"panicked at "#),
                log.contains("failed printing to stdout")
            ),
            "Some(101) true true",
        )
    }

    /// The daemon's life: ready on start with `run/` 0700, a socket and its pid; a second instance
    /// refused untouched; typed errors; a silent or vanished client survived; SIGTERM drains to
    /// exit 0 with its line logged, pid file and socket gone, and the log rotated at its cap.
    #[test]
    fn serve_life() -> Outcome {
        let root = temp("serve")?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let (mut daemon, ready) = serve(&root, &[("SANDMAN_LOG_CAP", "1")])?;
        let (pid, version) = (daemon.0.id(), VERSION);
        let health: Value = serde_json::from_str(&ready)?;
        same(
            &format!(
                "{} {} {} {} {}",
                health["machine"],
                health["pid"],
                health["state"],
                health["version"],
                health["since"].as_str().map_or(0, str::len)
            ),
            &format!(r#""studio" {pid} "ready" "{version}" 20"#),
        )?;
        same(
            &sandman(&envs, &["status"], "")?,
            &format!("0\n{{\"infer\":null,{}", ready.get(1..).unwrap_or_default()),
        )?;
        same(
            &sandman(&envs, &["serve"], "")?,
            "1\nsandman serve: already running\n",
        )?;
        let run = format!("{root}/run");
        same(
            &format!(
                "{:o} {} {}",
                fs::metadata(&run)?.mode() & 0o777,
                fs::metadata(format!("{run}/serve.sock"))?
                    .file_type()
                    .is_socket(),
                fs::read_to_string(format!("{run}/serve.pid"))?
            ),
            &format!("700 true {pid}"),
        )?;
        same(
            &format!(
                "{}{}{}",
                ask(&root, "not json\n")?,
                ask(&root, "{\"op\":\"nap\"}\n")?,
                ask(&root, "")?
            ),
            "{\"code\":\"bad_request\",\"ok\":false}\n{\"code\":\"unknown_op\",\"ok\":false}\n",
        )?;
        // gone before the reply: the write meets EPIPE, which must not kill the daemon
        UnixStream::connect(format!("{run}/serve.sock"))?.write_all(b"{\"op\":\"health\"}\n")?;
        same(&ask(&root, "{\"op\":\"health\"}\n")?, &ready)?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &pid.to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let logs =
            ["serve.log", "serve.log.1"].map(|file| fs::read_to_string(format!("{run}/{file}")));
        same(
            &logs
                .iter()
                .map(|log| {
                    log.as_ref()
                        .map_or("", |text| text.get(28..).unwrap_or_default())
                })
                .collect::<String>(),
            ",\"event\":\"exit\",\"reason\":\"signal TERM\"}\n,\"event\":\"infer\",\"outcome\":\"absent\"}\n",
        )?;
        let left = ["pid", "sock"].map(|kind| fs::exists(format!("{run}/serve.{kind}")));
        same(&format!("{left:?}"), "[Ok(false), Ok(false)]")
    }

    /// A group that never empties holds a stop for a bounded number of KILLs, not for good: an infer
    /// child's member, dead but unreaped by a parent that left the group, still takes a signal on
    /// Linux. That parent outlives the daemon.
    #[test]
    fn serve_kill_bound() -> Outcome {
        let root = temp("serve-kill-bound")?;
        let infer = format!(
            r#"perl -e 'fork or exit; setpgrp 0, 0; open F, ">", "{root}/parent.new"; print F $$; close F; rename "{root}/parent.new", "{root}/parent"; sleep 20' < /dev/null > /dev/null 2>&1 & sleep 20"#
        );
        let (mut daemon, _) = serve(&root, &[("SANDMAN_INFER", &infer)])?;
        let parent = || fs::read_to_string(format!("{root}/parent")).unwrap_or_default();
        until(|| !parent().is_empty())?;
        same(
            &format!(
                "{} {:?} {}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code(),
                kill("-KILL", &parent())?
            ),
            "true Some(0) true",
        )
    }

    /// Nothing a stopped daemon started outlives it, though a group's KILL can miss a process being
    /// forked as it lands: a model run and an infer child, each 8 chains of forks at every moment
    /// (bounded), three stops of both, and no member of either group is left at the exit.
    #[test]
    fn serve_kill() -> Outcome {
        let root = temp("serve-kill")?;
        let chains = |name: &str| {
            format!(
                "f() {{ [ $1 = 0 ] || f $(($1 - 1)) & }}; {} echo $$ > {root}/{name}.new; mv {root}/{name}.new {root}/{name}; wait; sleep 5",
                "f 5000 & ".repeat(8)
            )
        };
        let read = |name: &str| fs::read_to_string(format!("{root}/{name}")).unwrap_or_default();
        for _ in 0u8..3 {
            let (mut daemon, _) = serve(
                &root,
                &[
                    ("SANDMAN_INFER", &chains("infer")),
                    ("SANDMAN_REFLECT_MIN", "0"),
                    ("SANDMAN_REFLECT_MS", "0"),
                    ("SANDMAN_REFLECTOR", &chains("model")),
                    ("SANDMAN_TICK_MS", "10"),
                ],
            )?;
            until(|| !read("infer").is_empty() && !read("model").is_empty())?;
            let stopped = kill("-TERM", &daemon.0.id().to_string())?;
            let code = daemon.0.wait()?.code();
            let left =
                ["infer", "model"].map(|name| kill("-0", &format!("-{}", read(name).trim())).ok());
            same(
                &format!("{stopped} {code:?} {left:?}"),
                "true Some(0) [Some(false), Some(false)]",
            )?;
            for name in ["infer", "model"] {
                fs::remove_file(format!("{root}/{name}"))?;
            }
        }
        Ok(())
    }

    /// `serve` supervises `sandman-infer`: each spawn a `started` line with its pid, an exit an
    /// `exited` line (a failed spawn's error its status) and a respawn after the backoff; a stop
    /// TERMs the child's group, its own child with it, and KILLs a group outliving TERM a second
    /// on, with no `kill` on `PATH`, the daemon still exiting 0 with its exit line last. A daemon
    /// killed by SIGKILL closes the child's stdin, so the child stops and the next daemon's child
    /// holds what it held. `$SANDMAN_INFER` unset, the child is the file beside the daemon's
    /// executable, its link resolved, named as it is with `sandman` read `sandman-infer`; no such
    /// file, `absent`.
    #[test]
    fn supervise() -> Outcome {
        let root = temp("supervise")?;
        let read = |file: &str| fs::read_to_string(format!("{root}/{file}")).unwrap_or_default();
        // the log's lines, `at` dropped, and the supervisor's alone
        let logged = || -> Vec<Value> {
            read("run/serve.log")
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .map(|mut line| {
                    drop(line.as_object_mut().map(|fields| fields.remove("at")));
                    line
                })
                .collect()
        };
        let infer = || -> String {
            logged()
                .iter()
                .filter(|line| line["event"] == "infer")
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        // TERM; the exit line last
        let stop = |mut daemon: Daemon| -> Outcome {
            same(
                &format!(
                    "{} {:?}",
                    kill("-TERM", &daemon.0.id().to_string())?,
                    daemon.0.wait()?.code()
                ),
                "true Some(0)",
            )?;
            same(
                &logged()
                    .last()
                    .map_or(Value::Null, |line| line["event"].clone())
                    .to_string(),
                "\"exit\"",
            )
        };
        // the first run exits 3, the next waits on its own child
        let child = format!(
            "n=$(cat {root}/runs 2>/dev/null || echo 0); echo $((n + 1)) > {root}/runs; echo $$ >> {root}/pids; [ $n = 0 ] && exit 3; sleep 30 & echo $! > {root}/grandchild; wait"
        );
        let (restarting, _) = serve(
            &root,
            &[
                ("SANDMAN_INFER", &child),
                ("SANDMAN_INFER_BACKOFF_MS", "50"),
            ],
        )?;
        until(|| !read("grandchild").is_empty() && infer().lines().count() == 3)?;
        let grandchild = read("grandchild").trim().to_owned();
        stop(restarting)?;
        let pids: Vec<String> = read("pids").lines().map(str::to_owned).collect();
        same(
            &format!("{}\n{}", infer(), pids.join(" ")),
            &format!(
                "{{\"event\":\"infer\",\"outcome\":\"started\",\"pid\":{}}}\n{{\"event\":\"infer\",\"outcome\":\"exited\",\"status\":\"exit status: 3\"}}\n{{\"event\":\"infer\",\"outcome\":\"started\",\"pid\":{}}}\n{{\"event\":\"infer\",\"outcome\":\"exited\",\"status\":\"signal: 15 (SIGTERM)\"}}\n{}",
                pids.first().ok_or("no first pid")?,
                pids.get(1).ok_or("no second pid")?,
                pids.join(" ")
            ),
        )?;
        until(|| !kill("-0", &grandchild).unwrap_or(true))?;
        // TERM caught and outlived, on a PATH of `sh` and `sleep` alone: TERM first, then KILL
        let lean = format!("{root}/lean");
        fs::create_dir_all(&lean)?;
        for tool in ["sh", "sleep"] {
            symlink(format!("/bin/{tool}"), format!("{lean}/{tool}"))?;
        }
        let stubborn = format!(
            "exec 2>/dev/null; trap 'echo term >> {root}/termed' TERM; while :; do sleep 1; done"
        );
        fs::remove_file(format!("{root}/run/serve.log"))?;
        let (deaf, _) = serve(&root, &[("PATH", &lean), ("SANDMAN_INFER", &stubborn)])?;
        until(|| infer().contains("started"))?;
        stop(deaf)?;
        same(
            &format!(
                "{}{}",
                read("termed"),
                infer().lines().last().unwrap_or_default()
            ),
            "term\n{\"event\":\"infer\",\"outcome\":\"exited\",\"status\":\"signal: 9 (SIGKILL)\"}",
        )?;
        // no `sh` to spawn: the failure is the exit line, retried after the backoff
        fs::remove_file(format!("{root}/run/serve.log"))?;
        let (lost, _) = serve(
            &root,
            &[
                ("PATH", "/nonexistent"),
                ("SANDMAN_INFER", "x"),
                ("SANDMAN_INFER_BACKOFF_MS", "50"),
            ],
        )?;
        until(|| infer().lines().count() >= 2)?;
        stop(lost)?;
        same(
            infer().lines().next().unwrap_or_default(),
            "{\"event\":\"infer\",\"outcome\":\"exited\",\"status\":\"No such file or directory (os error 2)\"}",
        )?;
        // SIGKILLed: the child reads EOF and leaves, releasing its lock (a dir), so the next
        // daemon's child takes it and stays
        let reader = format!(
            "mkdir {root}/held || exit 1; echo $$ >> {root}/readers; while read -r _; do :; done; rmdir {root}/held"
        );
        fs::remove_file(format!("{root}/run/serve.log"))?;
        let (mut killed, _) = serve(&root, &[("SANDMAN_INFER", &reader)])?;
        until(|| !read("readers").is_empty())?;
        killed.0.kill()?;
        let _: ExitStatus = killed.0.wait()?;
        let first = read("readers").trim().to_owned();
        until(|| !kill("-0", &first).unwrap_or(true))?;
        let (again, _) = serve(&root, &[("SANDMAN_INFER", &reader)])?;
        until(|| read("readers").lines().count() == 2)?;
        thread::sleep(Duration::from_millis(300));
        same(
            &format!(
                "{} {}",
                kill("-0", read("readers").lines().nth(1).unwrap_or_default())?,
                infer().matches("exited").count()
            ),
            "true 0",
        )?;
        stop(again)?;
        // the default: a copy of this build as `sandman-next`, run through a link named `sandman`
        let bin = format!("{root}/bin");
        fs::create_dir_all(&bin)?;
        fs::create_dir_all(format!("{root}/link"))?;
        let _: u64 = fs::copy(env!("CARGO_BIN_EXE_sandman"), format!("{bin}/sandman-next"))?;
        symlink(
            format!("{bin}/sandman-next"),
            format!("{root}/link/sandman"),
        )?;
        let linked = || -> Result<Daemon, Box<dyn Error>> {
            let base = command(
                &[
                    ("SANDMAN_CONSOLIDATOR", "exit 9"),
                    ("SANDMAN_ENCODER", "exit 9"),
                    ("SANDMAN_MACHINE", "studio"),
                    ("SANDMAN_REFLECTOR", "exit 9"),
                    ("SANDMAN_ROOT", &root),
                ],
                &["serve"],
            );
            let mut program = Command::new(format!("{root}/link/sandman"));
            for (key, value) in base.get_envs() {
                let _: &mut Command = match value {
                    Some(set) => program.env(key, set),
                    None => program.env_remove(key),
                };
            }
            let mut spawned = Daemon(
                program
                    .arg("serve")
                    .env_remove("SANDMAN_INFER")
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
            let _: usize = BufReader::new(spawned.0.stdout.take().ok_or("stdout")?)
                .read_line(&mut String::new())?;
            Ok(spawned)
        };
        fs::remove_file(format!("{root}/run/serve.log"))?;
        stop(linked()?)?;
        same(&infer(), "{\"event\":\"infer\",\"outcome\":\"absent\"}")?;
        plant(
            &root,
            &[(
                "bin/sandman-infer-next",
                &format!("#!/bin/sh\necho \"$0\" > {root}/sibling\nexec sleep 30\n"),
            )],
        )?;
        fs::set_permissions(
            format!("{bin}/sandman-infer-next"),
            Permissions::from_mode(0o755),
        )?;
        fs::remove_file(format!("{root}/run/serve.log"))?;
        let sibled = linked()?;
        until(|| !read("sibling").is_empty())?;
        stop(sibled)?;
        same(
            &format!("{}{}", read("sibling"), infer()),
            &format!(
                "{}/sandman-infer-next\n{{\"event\":\"infer\",\"outcome\":\"started\",\"pid\":{}}}\n{{\"event\":\"infer\",\"outcome\":\"exited\",\"status\":\"signal: 15 (SIGTERM)\"}}",
                fs::canonicalize(&bin)?.display(),
                logged()
                    .iter()
                    .find(|line| line["outcome"] == "started")
                    .map_or(Value::Null, |line| line["pid"].clone())
            ),
        )
    }

    /// The tick's first job ends what never ended, of this machine's sessions started before the
    /// grace with no end since and no job naming them: one without a transcript `gone`, 20 a tick;
    /// one idle past the window taken, one a tick; each a `reconcile` log line. A live transcript, a
    /// job, an end since, a start inside the grace or another machine's session is left alone; a
    /// later start reads as running again in `chart`.
    #[test]
    fn reconcile() -> Outcome {
        let root = temp("reconcile")?;
        let claude = format!("{root}/claude");
        let envs = [
            ("CLAUDE_CONFIG_DIR", claude.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        // 21 without a transcript; a and b idle, c live, d a job's, e ended, f the laptop's
        let lost = |n: u8| format!("5b000000-0000-4000-8000-0000000000{n:02x}");
        let start = |session: &str, machine: &str| {
            format!(
                r#"{{"at":"2026-11-01T00:00:00Z","cwd":"/w","interactive":false,"kind":"start","machine":"{machine}","session":"{session}"}}"#
            )
        };
        let mut lines: Vec<String> = (0..21).map(|n| start(&lost(n), "studio")).collect();
        lines.extend(
            ["a", "b", "c", "d", "e"].map(|letter| start(&format!("{ID}{letter}"), "studio")),
        );
        lines.push(start(&format!("{ID}f"), "laptop"));
        lines.push(format!(
            r#"{{"at":"2026-11-01T01:00:00Z","kind":"end","machine":"studio","outcome":"gone","session":"{ID}e"}}"#
        ));
        plant(
            &root,
            &[
                ("ledger/2026/11/01.jsonl", &lines.join("\n")),
                ("claude/projects/-w/@a.jsonl", "{}\n"),
                ("claude/projects/-w/@b.jsonl", "{}\n"),
                ("claude/projects/-w/@c.jsonl", "{}\n"),
                ("claude/jobs/j/state.json", r#"{"sessionId":"@d"}"#),
            ],
        )?;
        for letter in ["a", "b"] {
            File::open(format!("{claude}/projects/-w/{ID}{letter}.jsonl"))?
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_767_225_600))?;
        }
        // 0 starts now, inside the grace
        let fresh = format!(r#"{{"kind":"start","session":"{ID}0"}}"#);
        same(&sandman(&envs, &["mark"], &fresh)?, "0\n")?;
        let (mut daemon, _) = serve(&root, &[("SANDMAN_TICK_MS", "1000")])?;
        let (log, day) = (format!("{root}/run/serve.log"), date(&["+%Y/%m/%d"])?);
        let prefix = format!("{root}/.archive/claude/{day}/");
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        // whole lines only: the daemon may be mid-write
        let pick = |file: &str, kind: &str| -> Vec<String> {
            read(file)
                .lines()
                .filter(|line| line.contains(kind))
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .map(|mut entry| {
                    entry["at"] = json!(entry["at"].as_str().map(str::len));
                    if let Some(path) = entry["archived"].as_str() {
                        entry["archived"] =
                            json!(path.strip_prefix(&prefix).and_then(|rest| rest.get(6..)));
                    }
                    entry.to_string()
                })
                .collect()
        };
        let reconciled = || pick(&log, r#""event":"reconcile""#);
        until(|| reconciled().len() >= 21)?;
        let first = reconciled();
        until(|| reconciled().len() >= 23)?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let line = |session: &str, event: &str, tail: &str| {
            format!(
                r#"{{{tail}"at":20,"cwd":"/w",{event}"kind":"end","machine":"studio","outcome":{}"session":"{session}"}}"#,
                if tail.is_empty() {
                    r#""gone","reason":"no end recorded","#
                } else {
                    r#""taken","reason":"idle","#
                }
            )
        };
        let want = |event: &str| {
            let idle = |letter: &str| {
                line(
                    &format!("{ID}{letter}"),
                    event,
                    &format!(r#""archived":"-projects--w-{ID}{letter}.jsonl","#),
                )
            };
            iter::once(idle("a"))
                .chain((0..20).map(|n| line(&lost(n), event, "")))
                .chain([idle("b"), line(&lost(20), event, "")])
                .collect::<Vec<_>>()
        };
        let logged = want(r#""event":"reconcile","#);
        same(
            &format!(
                "{first:?}\n{:?}\n{:?}",
                reconciled(),
                pick(&format!("{root}/ledger/{day}.jsonl"), r#""kind":"end""#)
            ),
            &format!(
                "{:?}\n{logged:?}\n{:?}",
                logged.iter().take(21).collect::<Vec<_>>(),
                want("")
            ),
        )?;
        // lost 00 resumes: running again; 01 stays gone
        let resumed = format!(r#"{{"kind":"start","session":"{}"}}"#, lost(0));
        same(&sandman(&envs, &["mark"], &resumed)?, "0\n")?;
        let out = sandman(&envs, &["chart"], "")?;
        let chart: Value =
            serde_json::from_str(out.strip_prefix("0\n").ok_or_else(|| out.clone())?)?;
        let rows: Vec<String> = chart["active"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                [lost(0), lost(1)]
                    .iter()
                    .any(|id| row["session"] == id.as_str())
            })
            .map(|row| {
                format!(
                    "{} {} {}",
                    row["end"].is_null(),
                    row["outcome"],
                    row["interactive"]
                )
            })
            .collect();
        same(
            &format!("{rows:?}"),
            r#"["true null false", "false \"gone\" false"]"#,
        )
    }

    /// The tick settles a held session once no job names it and its transcript has been quiet for
    /// the window, never before: a job still naming it or a touch inside the window holds it; a take
    /// that fails is logged and retried next tick; SIGTERM after still exits 0 with its exit line.
    #[test]
    fn settle() -> Outcome {
        let root = temp("settle")?;
        let claude = format!("{root}/claude");
        let envs = [
            ("CLAUDE_CONFIG_DIR", claude.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        // 1 keeps its job, 2 is touched inside the window, 3 cannot leave its project at first
        for (letter, project) in [("1", "-w"), ("2", "-w"), ("3", "-locked"), ("4", "-w")] {
            plant(
                &claude,
                &[
                    (&format!("projects/{project}/@{letter}.jsonl"), "{}\n"),
                    (
                        &format!("jobs/{letter}/state.json"),
                        &format!(r#"{{"sessionId":"{ID}{letter}"}}"#),
                    ),
                ],
            )?;
            let stdin = format!(r#"{{"kind":"start","reason":"logout","session":"{ID}{letter}"}}"#);
            same(
                &format!(
                    "{}{}",
                    sandman(&envs, &["mark"], &stdin)?,
                    sandman(&envs, &["take"], &stdin)?
                ),
                "0\n0\n",
            )?;
            if letter != "2" {
                File::open(format!("{claude}/projects/{project}/{ID}{letter}.jsonl"))?
                    .set_modified(UNIX_EPOCH + Duration::from_secs(1_794_216_600))?;
            }
            if letter != "1" {
                fs::remove_dir_all(format!("{claude}/jobs/{letter}"))?;
            }
        }
        // a recall for 4 after its held end does not hide it from the settle
        let recalled = format!("{ID}4");
        let out = sandman(&envs, &["recall", "--cue", "x", "--session", &recalled], "")?;
        same(out.lines().next().unwrap_or_default(), "0")?;
        let locked = format!("{claude}/projects/-locked");
        fs::set_permissions(&locked, Permissions::from_mode(0o555))?;
        let (mut daemon, _) = serve(
            &root,
            &[("SANDMAN_QUIET_MS", "60000"), ("SANDMAN_TICK_MS", "10")],
        )?;
        let (log, day) = (format!("{root}/run/serve.log"), date(&["+%Y/%m/%d"])?);
        let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
        until(|| {
            read(&log).contains(&format!("{ID}4")) && read(&log).contains("Permission denied")
        })?;
        fs::set_permissions(&locked, Permissions::from_mode(0o755))?;
        let ledger = format!("{root}/ledger/{day}.jsonl");
        until(|| read(&ledger).contains(&format!(r#""reason":"job gone","session":"{ID}3""#)))?;
        same(
            &format!(
                "{} {:?}",
                kill("-TERM", &daemon.0.id().to_string())?,
                daemon.0.wait()?.code()
            ),
            "true Some(0)",
        )?;
        let prefix = format!("{root}/.archive/claude/{day}/");
        let norm = |line: &str| -> Result<String, serde_json::Error> {
            let mut entry: Value = serde_json::from_str(line)?;
            entry["at"] = json!(entry["at"].as_str().map(str::len));
            if let Some(path) = entry["archived"].as_str() {
                entry["archived"] =
                    json!(path.strip_prefix(&prefix).and_then(|rest| rest.get(6..)));
            }
            Ok(entry.to_string())
        };
        let logged = read(&log)
            .lines()
            .filter(|line| line.contains(r#""event":"take""#))
            .map(norm)
            .collect::<Result<BTreeSet<_>, _>>()?;
        let latest = read(&ledger)
            .lines()
            .filter(|line| line.contains(r#""kind":"end""#))
            .map(norm)
            .collect::<Result<Vec<_>, _>>()?;
        let taken = |letter: &str, project: &str, event: &str| {
            format!(
                r#"{{"archived":"-projects-{project}-{ID}{letter}.jsonl","at":20,"cwd":null,{event}"kind":"end","machine":"studio","outcome":"taken","reason":"job gone","session":"{ID}{letter}"}}"#
            )
        };
        let held = |letter: &str, job: &str| {
            format!(
                r#"{{"at":20,"cwd":null,"job":"{job}","kind":"end","machine":"studio","outcome":"held","reason":"logout","session":"{ID}{letter}"}}"#
            )
        };
        same(
            &format!(
                "{logged:?}\n{latest:?}\n{}",
                // the 10 ms tick may encode a taken session before the TERM lands
                read(&log)
                    .lines()
                    .rfind(|line| !line.contains(r#""event":"encode""#))
                    .and_then(|line| line.get(28..))
                    .unwrap_or_default()
            ),
            &format!(
                "{:?}\n{:?}\n{}",
                BTreeSet::from([
                    format!(
                        r#"{{"at":20,"event":"take","reason":"Permission denied (os error 13)","session":"{ID}3"}}"#
                    ),
                    taken("3", "-locked", r#""event":"take","#),
                    taken("4", "-w", r#""event":"take","#),
                ]),
                [
                    held("1", "1"),
                    held("2", "2"),
                    held("3", "3"),
                    held("4", "4"),
                    taken("4", "-w", ""),
                    taken("3", "-locked", ""),
                ],
                r#","event":"exit","reason":"signal TERM"}"#
            ),
        )
    }

    /// `setup --print` prints the launchd plist for `dev.gigantic.sandman` on hotswap's link and
    /// writes nothing; `setup`, against a stub `launchctl` (`launchctl.log` its calls, `loaded/`
    /// its jobs, a bootout letting go one `print` later) over a HOME hotswap already laid out,
    /// boots out the old sandman's agents and removes their plists, has hotswap link
    /// `~/.local/bin/sandman` and load the upgrade agent, writes the plist and bootstraps it,
    /// its `EnvironmentVariables` the root alone (no `PATH`: launchd's own is searched), boots a
    /// loaded one out first, never a kickstart, fails on a failed bootstrap or a job
    /// still loaded past `$SANDMAN_BOOTOUT_MS`, and without a `launchctl` fails before writing
    /// anything; `upgrade` swaps under the manifest, green once the restarted daemon answers with
    /// the new version; `--remove` has hotswap forget the layout and the upgrade agent, then boots
    /// the daemon out and removes its plist and the link.
    #[test]
    fn setup() -> Outcome {
        let (root, path) = (temp("setup")?, env::var("PATH")?);
        let (home, bin) = (format!("{root}/home"), format!("{root}/bin"));
        let (agents, link) = (
            format!("{home}/Library/LaunchAgents"),
            format!("{home}/.local/bin/sandman"),
        );
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>EnvironmentVariables</key>
  <dict><key>SANDMAN_ROOT</key><string>{root}</string></dict>
  <key>ExitTimeOut</key>
  <integer>2</integer>
  <key>KeepAlive</key>
  <true/>
  <key>Label</key>
  <string>dev.gigantic.sandman</string>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>ProgramArguments</key>
  <array><string>{link}</string><string>serve</string></array>
  <key>RunAtLoad</key>
  <true/>
  <key>StandardErrorPath</key>
  <string>{root}/serve.err</string>
  <key>ThrottleInterval</key>
  <integer>10</integer>
</dict>
</plist>
"#
        );
        same(
            &sandman(
                &[("HOME", &home), ("PATH", &path), ("SANDMAN_ROOT", &root)],
                &["setup", "--print"],
                "",
            )?,
            &format!("0\n{plist}"),
        )?;
        same(&fs::read_dir(&root)?.count().to_string(), "0")?;
        // without launchctl (Linux), nothing is written
        same(
            &sandman(
                &[
                    ("HOME", &home),
                    ("PATH", "/usr/bin"),
                    ("SANDMAN_ROOT", &root),
                ],
                &["setup"],
                "",
            )?,
            "1\nsandman setup: launchctl: No such file or directory (os error 2) (setup installs a launchd agent, macOS only; --print prints the plist)\n",
        )?;
        same(&fs::read_dir(&root)?.count().to_string(), "0")?;
        plant(
            &root,
            &[
                (
                    "bin/curl",
                    "#!/bin/sh\nprintf https://github.com/jgeschwendt/sandman/releases/tag/v1\n",
                ),
                (
                    "bin/launchctl",
                    &format!(
                        r#"#!/bin/sh
printf '%s\n' "$*" >> {root}/launchctl.log
job=${{2##*/}}
case $1 in
print) [ -f {root}/loaded/$job.going ] && {{ rm {root}/loaded/$job.going; exit 0; }}; [ -f {root}/loaded/$job ] || exit 113;;
bootout) [ -f {root}/stuck ] || mv {root}/loaded/$job {root}/loaded/$job.going;;
bootstrap) [ -f {root}/fail ] && {{ echo 'Bootstrap failed: 5: Input/output error' >&2; exit 5; }}; touch {root}/loaded/$(basename $3 .plist);;
esac
"#
                    ),
                ),
                (
                    "home/Library/LaunchAgents/dev.gigantic.sandman.breathe.plist",
                    "",
                ),
                (
                    "home/Library/LaunchAgents/dev.gigantic.sandman.report.plist",
                    "",
                ),
                ("home/Library/LaunchAgents/io.jlg.other.plist", ""),
                ("loaded/dev.gigantic.sandman.report", ""),
            ],
        )?;
        for tool in ["curl", "launchctl"] {
            fs::set_permissions(format!("{bin}/{tool}"), Permissions::from_mode(0o755))?;
        }
        // hotswap's layout, its version 1 this build
        let layout = format!("{home}/.local/share/hotswap/sandman");
        let (stubbed, moved) = (format!("{bin}:{path}"), format!("{bin}:/moved:{path}"));
        let gui = format!(
            "gui/{}",
            String::from_utf8(Command::new("id").arg("-u").output()?.stdout)?.trim()
        );
        let label = format!("{gui}/dev.gigantic.sandman");
        let file = format!("{agents}/dev.gigantic.sandman.plist");
        let upgrade = format!("{agents}/dev.gigantic.sandman.upgrade.plist");
        let linked = format!(
            "linked {link} \u{2192} {}\n",
            fs::canonicalize(env!("CARGO_BIN_EXE_sandman"))?.display()
        );
        let swapped = format!(
            "print {gui}/dev.gigantic.sandman.upgrade\nprint-disabled {gui}\nbootstrap {gui} {upgrade}\n"
        );
        let run = |searched: &str, bound: &str, args: &[&str]| {
            sandman(
                &[
                    ("HOME", &home),
                    ("HOTSWAP_TEST_HOME", &home),
                    ("PATH", searched),
                    ("SANDMAN_BOOTOUT_MS", bound),
                    ("SANDMAN_ROOT", &root),
                ],
                args,
                "",
            )
        };
        let setup = |searched: &str, bound: &str, args: &[&str]| {
            run(searched, bound, &[&["setup"], args].concat())
        };
        let lay = || -> Outcome {
            fs::create_dir_all(format!("{layout}/1"))?;
            symlink(env!("CARGO_BIN_EXE_sandman"), format!("{layout}/1/sandman"))?;
            Ok(symlink("1", format!("{layout}/current"))?)
        };
        lay()?;
        let calls = || {
            let log = fs::read_to_string(format!("{root}/launchctl.log"))?;
            fs::remove_file(format!("{root}/launchctl.log")).map(|()| log)
        };
        // a bootout waits out one print that still finds the job
        same(
            &format!("{}{}", setup(&stubbed, "30000", &[])?, calls()?),
            &format!(
                "0
removed {agents}/dev.gigantic.sandman.breathe.plist
launchctl bootout {gui}/dev.gigantic.sandman.report
removed {agents}/dev.gigantic.sandman.report.plist
{linked}models: {root}/models wants qwen3-embedding-0.6b-q8_0.gguf (https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/main/Qwen3-Embedding-0.6B-Q8_0.gguf, SHA-256 06507c7b42688469c4e7298b0a1e16deff06caf291cf0a5b278c308249c3e439) and decider-flash-v1.2-q8_0.gguf (Perplexity's gated pplx-decider-flash-v1.2 GGUF repository, SHA-256 ffb27ade8976765b0e6943a0b7f5f3fd0f7042d45ad90256a76d608bcd3942c2)
wrote {file}
launchctl bootstrap {gui} {file}
print {gui}/dev.gigantic.sandman.breathe
print {gui}/dev.gigantic.sandman.breathe
print {gui}/dev.gigantic.sandman.reflect
print {gui}/dev.gigantic.sandman.reflect
print {gui}/dev.gigantic.sandman.report
bootout {gui}/dev.gigantic.sandman.report
print {gui}/dev.gigantic.sandman.report
print {gui}/dev.gigantic.sandman.report
{swapped}print {label}
print {label}
bootstrap {gui} {file}
"
            ),
        )?;
        let kept: BTreeSet<String> = fs::read_dir(&agents)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        same(
            &format!(
                "{kept:?}{}{}",
                fs::read_to_string(&file)? == plist,
                fs::read_link(&link)?.display()
            ),
            &format!(
                r#"{{"dev.gigantic.sandman.plist", "dev.gigantic.sandman.upgrade.plist", "io.jlg.other.plist"}}true{layout}/current/sandman"#
            ),
        )?;
        // both models in place: no models line from here on
        plant(
            &root,
            &[
                ("models/decider-flash-v1.2-q8_0.gguf", ""),
                ("models/qwen3-embedding-0.6b-q8_0.gguf", ""),
            ],
        )?;
        // the same plist loaded (whatever PATH setup ran with): booted out and loaded afresh
        let retired = format!(
            "print {gui}/dev.gigantic.sandman.breathe\nprint {gui}/dev.gigantic.sandman.breathe\nprint {gui}/dev.gigantic.sandman.reflect\nprint {gui}/dev.gigantic.sandman.reflect\nprint {gui}/dev.gigantic.sandman.report\nprint {gui}/dev.gigantic.sandman.report\n"
        );
        same(
            &format!("{}{}", setup(&moved, "30000", &[])?, calls()?),
            &format!(
                "0\n{linked}wrote {file}\nlaunchctl bootout {label}\nlaunchctl bootstrap {gui} {file}\n{retired}{swapped}print {label}\nbootout {label}\nprint {label}\nprint {label}\nbootstrap {gui} {file}\n"
            ),
        )?;
        same(&fs::read_to_string(&file)?, &plist)?;
        // the swap: setup (reloading the daemon), hotswap's kick of the daemon (booted out and
        // bootstrapped afresh from its plist, never kickstarted), then the smoke against the
        // daemon it restarted
        let (_daemon, _) = serve(&root, &[])?;
        same(
            &format!("{}{}", run(&stubbed, "30000", &["upgrade"])?, calls()?),
            &format!(
                "0\nsandman 1: green, 2 smoke probes\n{retired}{swapped}print {label}\nbootout {label}\nprint {label}\nprint {label}\nbootstrap {gui} {file}\nprint {label}\nprint-disabled {gui}\nbootout {label}\nprint {label}\nprint {label}\nbootstrap {gui} {file}\n"
            ),
        )?;
        same(
            &run(&stubbed, "0", &["upgrade", "--x"])?,
            "2\nusage: sandman upgrade [--check | --back | --retry]\n",
        )?;
        fs::write(format!("{root}/stuck"), "")?;
        same(
            &setup(&moved, "0", &["--remove"])?,
            &format!(
                "1\nlaunchctl bootout {label}\nsandman setup: dev.gigantic.sandman still loaded 0 ms after its bootout\n"
            ),
        )?;
        fs::remove_file(format!("{root}/stuck"))?;
        same(
            &setup(&moved, "30000", &["--remove"])?,
            &format!("0\nlaunchctl bootout {label}\nremoved {file}\nremoved {link}\n"),
        )?;
        same(
            &format!("{}{}", fs::exists(&upgrade)?, fs::exists(&layout)?),
            "falsefalse",
        )?;
        // nothing loaded, every bootstrap failing: hotswap's refused load is one line, the
        // daemon's fails setup
        lay()?;
        fs::write(format!("{root}/fail"), "")?;
        same(
            &setup(&moved, "0", &[])?,
            &format!(
                "1\n{linked}wrote {file}\nhotswap: {gui}/dev.gigantic.sandman.upgrade not loaded from {upgrade}: Bootstrap failed: 5: Input/output error\nsandman setup: launchctl bootstrap {gui} {file}: Bootstrap failed: 5: Input/output error\n"
            ),
        )
    }

    /// `show` prints a memory's or a trace's body under its name, type (a trace says so) and date,
    /// and logs the read; it refuses a path that escapes the banks or names no memory or trace file.
    #[test]
    fn show() -> Outcome {
        let root = temp("show")?;
        plant(&root, &CORPUS)?;
        let envs = [
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let session = format!("{ID}b");
        same(
            &sandman(
                &envs,
                &["show", "-work-alpha/project_vpn.md", "--session", &session],
                "",
            )?,
            "0\nAlpha deploys need the vpn (project) \u{b7} 2026-11-05T00:00:00Z\nConnect first.\n",
        )?;
        same(
            &sandman(&envs, &["show", "--", "-work-alpha/feedback_clock.md"], "")?,
            "0\nPass a clock in (feedback) \u{b7} 2026-11-02T00:00:00Z\nInject the clock.\n",
        )?;
        same(
            &sandman(&envs, &["show", "common/user_short.md"], "")?,
            "0\nPrefers short replies (user) \u{b7} undated\nShort.\n",
        )?;
        same(
            &sandman(&envs, &["show", "traces/-work-beta/feedback_retry.md"], "")?,
            "0\nBeta retries back off twice (feedback \u{b7} trace) \u{b7} 2026-11-06T00:00:00Z\nTwice, then stop.\n",
        )?;
        plant(
            &root,
            &[
                ("secret.md", "---\nname: outside\n---\n"),
                ("memories/-work-alpha/MEMORY.md", "index"),
            ],
        )?;
        for wanted in [
            "../secret.md",
            &format!("{root}/secret.md"),
            "-work-alpha",
            "-work-alpha/MEMORY.md",
            "-work-alpha/../../secret.md",
            "-work-beta/feedback_retry.md",
            "traces/-work-alpha/project_vpn.md",
            "",
        ] {
            same(
                &sandman(&envs, &["show", wanted], "")?,
                &format!(
                    "1\nsandman show: no memory {wanted} (want [traces/]<bank>/<file>.md or knowledge/<topic>/<file>.md under {root})\n"
                ),
            )?;
        }
        same(
            &ledger(&root)?,
            &format!(
                "{{\"at\":\"A\",\"file\":\"-work-alpha/project_vpn.md\",\"id\":\"1a2b3c4d5e6f\",\"kind\":\"show\",\"machine\":\"studio\",\"session\":\"{session}\"}}\n{{\"at\":\"A\",\"file\":\"-work-alpha/feedback_clock.md\",\"id\":null,\"kind\":\"show\",\"machine\":\"studio\",\"session\":null}}\n{{\"at\":\"A\",\"file\":\"common/user_short.md\",\"id\":null,\"kind\":\"show\",\"machine\":\"studio\",\"session\":null}}\n{{\"at\":\"A\",\"file\":\"traces/-work-beta/feedback_retry.md\",\"id\":null,\"kind\":\"show\",\"machine\":\"studio\",\"session\":null}}"
            ),
        )
    }

    /// `status` with no daemon prints down and exits 1; against a daemon of another version it
    /// passes the health through and names both versions and the fix on stderr. Its `infer` is the
    /// child's own health, null while it does not answer, and a child of another version is named
    /// the same way.
    #[test]
    fn status() -> Outcome {
        let root = temp("status")?;
        let status = || sandman(&[("SANDMAN_ROOT", &root)], &["status"], "");
        same(&status()?, "1\n{\"code\":\"down\",\"ok\":false}\n")?;
        fs::create_dir_all(format!("{root}/run"))?;
        // a fake daemon on `<root>/run/<daemon>.sock` answering every connection with `reply`
        let answer = |daemon: &str, reply: String| -> Outcome {
            let sock = format!("{root}/run/{daemon}.sock");
            drop(fs::remove_file(&sock));
            let listener = UnixListener::bind(sock)?;
            drop(thread::spawn(move || -> io::Result<()> {
                for mut conn in listener.incoming().flatten() {
                    // read the request first: closing on an unread request resets the client's write
                    let _: usize = BufReader::new(&conn).read_line(&mut String::new())?;
                    conn.write_all(reply.as_bytes())?;
                }
                Ok(())
            }));
            Ok(())
        };
        answer("serve", "{\"ok\":true,\"version\":\"0.0.0\"}\n".to_owned())?;
        let daemon = format!(
            "sandman status: the daemon is 0.0.0, this client {VERSION}; swap it: sandman setup\n"
        );
        same(
            &status()?,
            &format!("0\n{{\"infer\":null,\"ok\":true,\"version\":\"0.0.0\"}}\n{daemon}"),
        )?;
        answer(
            "infer",
            format!("{{\"ok\":true,\"state\":\"ready\",\"version\":\"{VERSION}\"}}\n"),
        )?;
        same(
            &status()?,
            &format!(
                "0\n{{\"infer\":{{\"ok\":true,\"state\":\"ready\",\"version\":\"{VERSION}\"}},\"ok\":true,\"version\":\"0.0.0\"}}\n{daemon}"
            ),
        )?;
        answer(
            "infer",
            "{\"ok\":true,\"state\":\"booting\",\"version\":\"0.0.1\"}\n".to_owned(),
        )?;
        same(
            &status()?,
            &format!(
                "0\n{{\"infer\":{{\"ok\":true,\"state\":\"booting\",\"version\":\"0.0.1\"}},\"ok\":true,\"version\":\"0.0.0\"}}\n{daemon}sandman status: sandman-infer is 0.0.1, this client {VERSION}; swap it: sandman setup\n"
            ),
        )
    }

    /// `take` writes nothing for bad stdin (exit 2), a session without a start mark, or a resume;
    /// else one end line: skipped, held by a job, taken past it on `clear` or once the job has moved
    /// on, gone without a transcript, taken with its sidecar and pointer, `-2-` on a same-second
    /// clash; a rename that fails is exit 1 and no line.
    #[test]
    fn take() -> Outcome {
        let root = temp("take")?;
        let claude = format!("{root}/claude");
        let envs = [
            ("CLAUDE_CONFIG_DIR", claude.as_str()),
            ("SANDMAN_MACHINE", "studio"),
            ("SANDMAN_ROOT", root.as_str()),
        ];
        let take = |extra: &[(&str, &str)], letter: &str, rest: &str| {
            sandman(
                &[&envs[..], extra].concat(),
                &["take"],
                &format!(r#"{{"session":"{ID}{letter}"{rest}}}"#),
            )
        };
        let ran = |command: &str| {
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "input": {"command": command}}]}})
                .to_string()
        };
        let numbered: Vec<String> = (1u8..=21)
            .map(|n| format!(r#"sandman remember "{n}""#))
            .collect();
        let transcript = [
            r#"{"type":"attachment","cwd":"/forged\n## Banks"}"#.to_owned(),
            r#"{"type":"attachment","cwd":"/work/alpha","sessionId":"sample"}"#.to_owned(),
            "not json".to_owned(),
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"noise"}]}}"#.to_owned(),
            r#"{"type":"user","message":{"content":"   "}}"#.to_owned(),
            r#"{"type":"user","cwd":"/elsewhere","message":{"content":[{"type":"text","text":"sample:  tighten\n the   parser"}]}}"#.to_owned(),
            ran(&numbered.join("; ")),
            ran(r#"sandman remember "sample: first body" && sandman remember --help && orrery attend "sample: orrery body""#),
            ran(r#"sandman remember \"sample: escaped \\ body\" && sandman remember \"open"#),
            ran(r#"sandman remember "a \"quoted\" \\ word \n  spaced" && sandman remember "dangling\"#),
            json!({"type": "user", "message": {"content": "<bash-input>orrery attend \"sample: legacy body\"</bash-input>"}}).to_string(),
            json!({"type": "user", "message": {"content": "sandman remember \"sample: typed\""}}).to_string(),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "sandman remember \"sample: said\""}]}}).to_string(),
            ran(r#"sandman remember "sample: first body""#),
        ]
        .join("\n");
        let bare = "{\"type\":\"assistant\"}\n";
        plant(
            &claude,
            &[
                ("projects/-work-alpha/@a.jsonl", &transcript),
                ("projects/-work-alpha/@a/subagents/agent.jsonl", "{}\n"),
                ("projects/-work-alpha/@b.jsonl", bare),
                ("projects/-work-alpha/@c.jsonl", bare),
                ("projects/-work-alpha/@e.jsonl", bare),
                ("projects/-work-alpha/@0.jsonl", bare),
                ("projects/-work-locked/@f.jsonl", bare),
                // a finished job holds as a working one does: the agents view still lists it
                (
                    "jobs/j1/state.json",
                    r#"{"resumeSessionId":"@b","sessionId":"@8","state":"done"}"#,
                ),
                (
                    "jobs/j2/state.json",
                    r#"{"resumeSessionId":"@9","sessionId":"@c","state":"running"}"#,
                ),
                ("jobs/pins.json", "[]"),
            ],
        )?;
        for letter in ["a", "c"] {
            File::open(format!("{claude}/projects/-work-alpha/{ID}{letter}.jsonl"))?
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_794_216_600))?;
        }
        let bad = [
            sandman(&envs, &["take"], "not json")?,
            sandman(&envs, &["take"], "{}")?,
            sandman(&envs, &["take"], r#"{"session":"short"}"#)?,
        ];
        same(
            &format!("{}{bad:?}", fs::exists(format!("{root}/ledger"))?),
            &format!(
                "false{:?}",
                ["2\nsandman take: stdin is not {\"session\":\"<uuid>\",...}\n"; 3]
            ),
        )?;
        for letter in ["a", "b", "c", "d", "e", "f"] {
            same(
                &sandman(
                    &envs,
                    &["mark"],
                    &format!(r#"{{"kind":"start","session":"{ID}{letter}"}}"#),
                )?,
                "0\n",
            )?;
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        // `date -r` takes a file on GNU and BSD alike (seconds on BSD only)
        let stamp = |second: u64| -> Result<String, Box<dyn Error>> {
            let clock = format!("{root}/clock");
            File::create(&clock)?.set_modified(UNIX_EPOCH + Duration::from_secs(second))?;
            date(&["-r", &clock, "+%Y/%m/%d"])
        };
        // an earlier copy of e at every second of ten minutes, so its take meets one whenever the
        // ten takes before it are done
        let days = [stamp(now)?, stamp(now + 600)?];
        let earlier: Vec<String> = (now..now + 600)
            .map(|second| {
                let later = second.div_euclid(86_400) > now.div_euclid(86_400);
                let clock = second.rem_euclid(86_400);
                format!(
                    "{root}/.archive/claude/{}/{:02}{:02}{:02}-projects--work-alpha-{ID}e.jsonl",
                    days[usize::from(later)],
                    clock.div_euclid(3600),
                    clock.rem_euclid(3600).div_euclid(60),
                    clock.rem_euclid(60)
                )
            })
            .collect();
        for day in &days {
            fs::create_dir_all(format!("{root}/.archive/claude/{day}"))?;
        }
        for path in &earlier {
            fs::write(path, "earlier\n")?;
        }
        let logout = r#","reason":"logout""#;
        let runs = [
            take(&[], "0", logout)?,
            take(&[], "a", r#","reason":"resume""#)?,
            take(&[("SANDMAN_NO_TAKE", "1")], "a", logout)?,
            take(&[("CLAUDE_MEMORY_PIPELINE", "1")], "a", logout)?,
            take(&[], "b", logout)?,
            take(&[], "b", r#","reason":"clear""#)?,
            take(&[], "c", r#","cwd":"/work/gamma","reason":"other""#)?,
            take(&[], "d", logout)?,
            take(&[], "a", r#","cwd":"/stdin","reason":"prompt_input_exit""#)?,
            take(&[], "e", logout)?,
        ];
        let locked = format!("{claude}/projects/-work-locked");
        fs::set_permissions(&locked, Permissions::from_mode(0o555))?;
        let failed = take(&[], "f", logout)?;
        fs::set_permissions(&locked, Permissions::from_mode(0o755))?;
        same(
            &format!("{}{failed}", runs.concat()),
            &format!(
                "{}1\nsandman take: Permission denied (os error 13)\n",
                "0\n".repeat(10)
            ),
        )?;
        let day = date(&["+%Y/%m/%d"])?;
        let prefix = format!("{root}/.archive/claude/{day}/");
        let closing = fs::read_to_string(format!("{root}/ledger/{day}.jsonl"))?
            .lines()
            .filter(|line| line.contains(r#""kind":"end""#))
            .map(|line| {
                let mut end: Value = serde_json::from_str(line)?;
                end["at"] = json!(end["at"].as_str().map(str::len));
                if let Some(path) = end["archived"].as_str() {
                    end["archived"] =
                        json!(path.strip_prefix(&prefix).and_then(|rest| rest.get(6..)));
                }
                Ok(end.to_string())
            })
            .collect::<Result<Vec<_>, serde_json::Error>>()?;
        same(&closing.join("\n"), &[
            format!(r#"{{"at":20,"cwd":null,"kind":"end","machine":"studio","outcome":"skipped","reason":"logout","session":"{ID}a"}}"#),
            format!(r#"{{"at":20,"cwd":null,"kind":"end","machine":"studio","outcome":"skipped","reason":"logout","session":"{ID}a"}}"#),
            format!(r#"{{"at":20,"cwd":null,"job":"j1","kind":"end","machine":"studio","outcome":"held","reason":"logout","session":"{ID}b"}}"#),
            format!(r#"{{"archived":"-projects--work-alpha-{ID}b.jsonl","at":20,"cwd":null,"kind":"end","machine":"studio","outcome":"taken","reason":"clear","session":"{ID}b"}}"#),
            format!(r#"{{"archived":"-projects--work-alpha-{ID}c.jsonl","at":20,"cwd":"/work/gamma","kind":"end","machine":"studio","outcome":"taken","reason":"other","session":"{ID}c"}}"#),
            format!(r#"{{"at":20,"cwd":null,"kind":"end","machine":"studio","outcome":"gone","reason":"logout","session":"{ID}d"}}"#),
            format!(r#"{{"archived":"-projects--work-alpha-{ID}a.jsonl","at":20,"cwd":"/stdin","kind":"end","machine":"studio","outcome":"taken","reason":"prompt_input_exit","session":"{ID}a"}}"#),
            format!(r#"{{"archived":"-2-projects--work-alpha-{ID}e.jsonl","at":20,"cwd":null,"kind":"end","machine":"studio","outcome":"taken","reason":"logout","session":"{ID}e"}}"#),
        ].join("\n"))?;
        let archived = |letter: &str| -> io::Result<String> {
            let suffix = format!("-projects--work-alpha-{ID}{letter}.jsonl");
            Ok(fs::read_dir(&prefix)?
                .flatten()
                .map(|entry| entry.path().to_string_lossy().into_owned())
                .find(|path| path.ends_with(&suffix) && !path.contains("-2-"))
                .unwrap_or_default())
        };
        let (alpha, gamma) = (archived("a")?, archived("c")?);
        let mut highlights: Vec<String> = (7u8..=21).map(|n| n.to_string()).collect();
        highlights.extend(
            [
                "sample: orrery body",
                r"sample: escaped \ body",
                r#"a "quoted" \ word \n spaced"#,
                "sample: legacy body",
                "sample: first body",
            ]
            .map(str::to_owned),
        );
        let pointer =
            |letter: &str| fs::read_to_string(format!("{root}/memories/.recent/{ID}{letter}.json"));
        same(
            &format!(
                "{}{}{:?}",
                pointer("a")?,
                pointer("c")?,
                [
                    format!("{claude}/projects/-work-alpha/{ID}a.jsonl"),
                    format!("{claude}/projects/-work-alpha/{ID}a"),
                    format!(
                        "{}-dir/subagents/agent.jsonl",
                        alpha.trim_end_matches(".jsonl")
                    ),
                    format!("{claude}/projects/-work-alpha/{ID}0.jsonl"),
                ]
                .map(fs::exists)
                .map(Result::ok)
            ),
            &format!(
                r#"{{"archived":{},"cwd":"/work/alpha","ended":"2026-11-09T09:30:00Z","title":"sample: tighten the parser","highlights":{}}}
{{"archived":{},"cwd":"/work/gamma","ended":"2026-11-09T09:30:00Z","title":"{ID}c","highlights":[]}}
[Some(false), Some(false), Some(true), Some(true)]"#,
                json!(alpha),
                json!(highlights),
                json!(gamma)
            ),
        )?;
        let kept = earlier
            .iter()
            .map(fs::read_to_string)
            .collect::<io::Result<String>>()?;
        same(&kept, &"earlier\n".repeat(earlier.len()))
    }

    /// `version` prints the release (a checkout's: the crate version) and the build (the commit, `-dirty` over uncommitted
    /// work), one word, what the daemon's health carries.
    #[test]
    fn version() -> Outcome {
        let build = VERSION
            .strip_prefix(concat!(env!("SANDMAN_RELEASE"), "-"))
            .filter(|build| !build.is_empty() && !build.contains(' '))
            .ok_or(VERSION)?;
        same(
            &sandman(&[], &["version"], "")?,
            &format!("0\n{}-{build}\n", env!("SANDMAN_RELEASE")),
        )
    }

    /// No verb, or an unknown one, prints the twelve-line usage and exits 2; `--help`, alone or
    /// after a verb, prints it and exits 0; `$HOME` stands in for an unset `SANDMAN_ROOT`.
    #[test]
    fn usage() -> Outcome {
        let home = temp("usage")?;
        for (args, code) in [
            (&[][..], "2"),
            (&["nap"], "2"),
            (&["--help"], "0"),
            (&["show", "--help"], "0"),
        ] {
            let out = sandman(&[("HOME", &home)], args, "")?;
            same(
                &format!(
                    "{} {}",
                    out.get(..2).unwrap_or_default(),
                    out.lines().count()
                ),
                &format!("{code}\n 13"),
            )?;
        }
        Ok(())
    }
}
