//! Programs that run on the server.

use super::*;

impl Client {
    /// Start a script and return its task.
    fn start_script(&mut self, code: &str) -> String {
        self.start_script_with(json!({ "code": code }))
    }

    fn start_script_with(&mut self, mut arguments: Value) -> String {
        if arguments.get("id").is_none() && arguments.get("cwd").is_none() {
            arguments["cwd"] = json!(self.folder.path());
        }
        let created = self.call("run_script", arguments);
        assert_eq!(created["resultType"], "task", "{created}");
        created["taskId"].as_str().unwrap().to_owned()
    }

    /// What a script returns, and what is said about it.
    fn script(&mut self, code: &str) -> (Value, String) {
        let task = self.start_script(code);
        let state = self.wait(&task);
        assert_eq!(state["result"]["isError"], false, "{state}");
        let (text, about) = texts(&state["result"]);
        (serde_json::from_str(&text).unwrap_or(json!(text)), about)
    }

    fn script_error(&mut self, code: &str) -> (String, String) {
        let task = self.start_script(code);
        let state = self.wait(&task);
        assert_eq!(state["result"]["isError"], true, "{state}");
        texts(&state["result"])
    }

    /// The only script, once it is as wanted.
    fn script_when(&mut self, wanted: impl Fn(&Value) -> bool) -> Value {
        let overview = self.overview_when(|overview| wanted(&overview["scripts"][0]));
        overview["scripts"][0].clone()
    }

    fn leave(mut self) {
        drop(self.stdin.take());
        assert!(self.server.wait().unwrap().success());
    }

    fn answer(&mut self, task: &str, state: &Value, decision: &str) {
        let key = state["inputRequests"].as_object().unwrap().keys().next();
        let answer = json!({ "action": "accept", "content": { "decision": decision } });
        let answers = json!({ key.expect("a question"): answer });
        self.request(
            "tasks/update",
            json!({ "taskId": task, "inputResponses": answers }),
        );
    }
}

fn id_of(about: &str) -> String {
    let id = about.lines().next().unwrap().strip_prefix("script: ");
    id.expect(about).to_owned()
}

#[test]
fn a_program_asks_agents_and_goes_on() {
    let mut client = Client::with_tasks();
    let (answers, about) = client.script(
        r#"const schema: object = { type: "object", properties: { count: { type: "integer" } } };
        const [plain, data] = await Promise.all([
          ask({ agent: "fake", prompt: "hello" }),
          ask({ agent: "The fake", prompt: 'answer\n{"count": 3}', schema }),
        ]);
        console.log("both", { are: "there" }, [1]);
        const more = await ask({ agent: "fake", prompt: "again", session: plain.session });
        return { plain, value: data.value, text: data.text, same: more.session === plain.session, more: more.text }"#,
    );
    let session = answers["plain"]["session"].as_str().unwrap();
    assert_eq!(
        answers,
        json!({
            "plain": { "agent": "fake", "session": session, "text": "hello (prompt 1, small, edit)" },
            "value": { "count": 3 }, "text": r#"{"count":3}"#, "same": true,
            "more": "again (prompt 2, small, edit)",
        })
    );
    assert!(
        about.ends_with("\nlog:\nboth {\"are\":\"there\"} [1]"),
        "{about}"
    );
    assert!(id_of(&about).starts_with("script-"), "{about}");
}

#[test]
fn a_program_has_its_arguments_and_the_other_tools() {
    let mut client = Client::with_tasks();
    let task = client.start_script_with(json!({
        "args": { "names": ["fake"] },
        "code": r#"const info = await agents({ agent: args.names[0] });
            const { usage } = await sessions({ usage: "total", since: "1d" });
            const best = await agents({ pick: { best: "coding_agent" }, limit: 1 });
            const where = await ask({ agent: "fake", prompt: "where", cwd: "sub" });
            [info.agents[0].id, usage, best.models.length, where.text.startsWith(cwd), where.text.slice(-4), script]"#,
    }));
    // The last expression counts as well as a `return`.
    std::fs::create_dir(client.folder.path().join("sub")).unwrap();
    let state = client.wait(&task);
    let (text, about) = texts(&state["result"]);
    let expected = json!(["fake", [], 1, true, "/sub", id_of(&about)]);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        expected,
        "{state}"
    );
}

#[test]
fn several_answers_come_as_a_list() {
    let mut client = Client::with_tasks();
    let pick = r#"pick: { best: "coding_agent", count: 2, agents: ["fake", "other"] }"#;
    let (found, _) = client.script(&format!(
        r#"return await ask({{ {pick}, prompt: "other fails" }})"#
    ));
    let answers = found["answers"].as_array().unwrap();
    assert_eq!(answers[0]["agent"], "fake");
    assert_eq!(
        (&answers[0]["text"], &answers[0]["model"]),
        (&json!("done"), &json!("large"))
    );
    assert_eq!(answers[1]["error"], "out of quota");
    assert!(
        found["about"]
            .as_str()
            .unwrap()
            .contains("Artificial Analysis")
    );
    let (error, _) = client.script_error(&format!(r#"await ask({{ {pick}, prompt: "fail" }})"#));
    assert!(
        error.contains("All have failed:\nfake: out of quota\nother: out of quota"),
        "{error}"
    );
}

#[test]
fn an_error_says_where_it_is() {
    let mut client = Client::with_tasks();
    let mut error = |code: &str| client.script_error(code).0;
    assert_eq!(
        error("const a = 1;\nfoo.bar()"),
        "ReferenceError: Unknown identifier 'foo'.\n    at <program>:2:1\n\n> 2 | foo.bar()"
    );
    let unknown = error("let x;\n\nawait ask({ agent: 'nobody', prompt: 'hi' })");
    assert!(
        unknown.starts_with("Error: There is no agent `nobody`. Known: off, fake"),
        "{unknown}"
    );
    assert!(
        unknown.ends_with("<program>:3:1\n\n> 3 | await ask({ agent: 'nobody', prompt: 'hi' })"),
        "{unknown}"
    );
    assert!(!unknown.contains("agentpool:"), "{unknown}");
    // The place of a call is known, too, if only others wait for its promise.
    let several = error(
        "const all = ['fail'].map(prompt =>\n  ask({ agent: 'fake', prompt }))\nawait Promise.all(all)",
    );
    assert!(
        several.starts_with("Error: out of quota\nsession: session-1"),
        "{several}"
    );
    assert!(
        several.ends_with("> 2 |   ask({ agent: 'fake', prompt }))"),
        "{several}"
    );
    let wrong = error("await ask({ agent: 'fake', promt: 'hi' })");
    assert!(
        wrong.contains("ask: unknown field `promt`, expected one of `agent`"),
        "{wrong}"
    );
    let function = error("await ask({ agent: 'fake', prompt: () => 1 })");
    assert!(
        function.contains("contains a function") && function.contains("> 1 |"),
        "{function}"
    );
    assert!(error("await sleep('soon')").contains("number of milliseconds"));

    // What can't be read as a program does not even start.
    let answer = client.call("run_script", json!({ "code": "const a = 1\nreturn a +" }));
    assert_eq!(answer["isError"], true, "{answer}");
    let (text, _) = texts(&answer);
    assert!(
        text.contains("SyntaxError") && text.contains("> 2 | return a +"),
        "{text}"
    );
    for (arguments, expected) in [
        (json!({}), "Give either the `code`"),
        (json!({ "code": "1", "cwd": "here" }), "absolute path"),
        (json!({ "id": "script-1", "args": 1 }), "leave them out"),
        (json!({ "id": "script-1" }), "There is no script `script-1`"),
    ] {
        let answer = client.call("run_script", arguments);
        assert!(texts(&answer).0.contains(expected), "{answer}");
    }
    let states = client.overview()["scripts"].take();
    let states = states.as_array().unwrap();
    assert!(
        states.iter().all(|script| script["state"] == "failed"),
        "{states:?}"
    );
}

#[test]
fn a_promise_nobody_awaits_does_not_fail_in_silence() {
    let mut client = Client::with_tasks();
    let (result, about) =
        client.script("ask({ agent: 'nobody', prompt: 'hi' })\nawait sleep(200)\nreturn 'done'");
    assert_eq!(result, "done");
    assert!(
        about.contains("un-awaited promise: Error: There is no agent `nobody`"),
        "{about}"
    );
    assert!(about.contains("> 1 | ask({ agent: 'nobody'"), "{about}");
    // Also seen while the program goes on.
    let task = client.start_script("ask({ agent: 'nobody', prompt: 'hi' }); await sleep(1e12)");
    let start = Instant::now();
    loop {
        let state = client.request("tasks/get", json!({ "taskId": task }));
        let message = state["statusMessage"].as_str().unwrap_or_default();
        if message.starts_with("Error: There is no agent") {
            break;
        }
        assert!(start.elapsed() < PATIENCE, "{state}");
    }
}

#[test]
fn prompts_that_still_run_at_the_end_are_cancelled() {
    let mut client = Client::with_tasks();
    let (first, about) = client.script(
        "return (await Promise.race([ask({ agent: 'fake', prompt: 'hang' }), ask({ agent: 'other', prompt: 'hello' })])).agent",
    );
    assert_eq!(first, "other");
    assert!(
        about.contains("Still running at the end, so cancelled: fake, \"hang\""),
        "{about}"
    );
    client.overview_when(|overview| overview["prompts"] == json!([]));
    let (error, about) = client.script_error(
        "await Promise.all([ask({ agent: 'fake', prompt: 'hang' }), ask({ agent: 'fake', prompt: 'fail' })])",
    );
    assert!(error.starts_with("Error: out of quota"), "{error}");
    assert!(about.contains("cancelled: fake, \"hang\""), "{about}");
    client.overview_when(|overview| overview["prompts"] == json!([]));
}

#[test]
fn cancelling_a_script_cancels_its_prompts_and_removes_their_worktrees() {
    let mut client = Client::with_tasks();
    let repo = repository(&client.folder);
    let code = format!(
        "console.log('starts'); await ask({{ agent: 'fake', prompt: 'hang', cwd: {repo:?}, worktree: true }})"
    );
    let task = client.start_script(&code);
    let overview = client.overview_when(|overview| overview["prompts"][0]["session"].is_string());
    let script = &overview["scripts"][0];
    assert_eq!(overview["prompts"][0]["script"], script["id"]);
    assert_eq!(
        (&script["state"], &script["client"]),
        (&json!("running"), &json!("test"))
    );
    assert_eq!(script["waits_for"], json!(["answer of fake, \"hang\""]));
    assert_eq!(script["last_log"], "starts");
    assert_eq!(worktrees(&repo).len(), 1);
    client.request("tasks/cancel", json!({ "taskId": task }));
    assert_eq!(client.wait(&task)["status"], "cancelled");
    let script = client.script_when(|script| script["state"] == "cancelled");
    client.overview_when(|overview| overview["prompts"] == json!([]));
    wait_until("the worktree goes", || worktrees(&repo).is_empty());

    // Its log is still there, and it can't be cancelled again.
    let task = client.start_script_with(json!({ "id": script["id"] }));
    let state = client.wait(&task);
    let (text, about) = texts(&state["result"]);
    assert_eq!(text, "The script was cancelled.");
    assert!(about.ends_with("log:\nstarts"), "{about}");
    let again = client.call("cancel_prompt", json!({ "script": script["id"] }));
    assert!(texts(&again).0.contains("has ended already"), "{again}");
}

#[test]
fn a_program_that_never_ends_blocks_nothing_and_can_be_stopped() {
    let mut client = Client::with_tasks();
    let loops = [
        "while (true) {}",
        "for (;;) await null",
        "const again = async () => { for (;;) await 1 }; again(); await again()",
        // One step of the engine that takes for ever.
        "'a'.repeat(40).match(/^(a+)+b$/)",
        "for (;;) { try { while (true) {} } catch {} }",
    ];
    // More than the server has threads.
    let count = std::thread::available_parallelism()
        .map_or(8, usize::from)
        .min(8);
    let codes = loops.iter().cycle().take(count + loops.len());
    let tasks: Vec<_> = codes.map(|code| client.start_script(code)).collect();
    let (answer, _) = client.finish("hello", json!({}));
    assert_eq!(answer, "hello (prompt 1, small, edit)");
    for task in &tasks[1..] {
        client.request("tasks/cancel", json!({ "taskId": task }));
        assert_eq!(client.wait(task)["status"], "cancelled");
    }
    client.overview_when(|overview| {
        let scripts = overview["scripts"].as_array().unwrap();
        scripts.iter().filter(|s| s["state"] == "running").count() == 1
    });
    // The other one ends with the server.
    let start = Instant::now();
    client.leave();
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_script_that_takes_too_much_memory_ends_alone() {
    let mut client = Client::with_tasks();
    let (error, _) =
        client.script_error("const all = []; for (;;) all.push('x'.repeat(1e6) + all.length)");
    assert_eq!(error, "The program has used over 256 MB of memory.");
    assert_eq!(client.script("return 1 + 1").0, 2);
}

#[test]
fn a_large_result_is_cut_and_can_be_read_in_parts() {
    let mut client = Client::with_tasks();
    let task = client.start_script(
        "for (let i = 0; i < 5000; i++) console.log('line', i); return { a: 'ä'.repeat(50000), b: 2 }",
    );
    let state = client.wait(&task);
    let (text, about) = texts(&state["result"]);
    assert!(
        text.len() < 41_000 && text.contains("[cut off here: 100"),
        "{}",
        text.len()
    );
    assert!(about.len() < 20_000 && about.contains("earlier lines are left out]\nline "));
    assert!(about.ends_with("line 4999"), "{about}");
    let id = id_of(&about);
    assert!(
        about.contains(&format!("await result(\"{id}\")")),
        "{about}"
    );
    let code = format!("const all = await result(\"{id}\"); return [all.a.length, all.b]");
    assert_eq!(client.script(&code).0, json!([50000, 2]));
    let (error, _) = client.script_error("return ['x'.repeat(9e6), 'x'.repeat(9e6)]");
    assert_eq!(error, "The result is over 16 MB: return less.");
}

#[test]
fn a_script_goes_on_without_its_client() {
    let shared = Shared::start(&folder());
    let mut one = shared.client("one");
    one.start_script(
        "const before = await ask({ agent: 'fake', prompt: 'hello' }); const { text } = await ask({ agent: 'fake', prompt: 'permission' }); return [before.text, text]",
    );
    one.overview_when(|overview| overview["prompts"][0]["waits_for_answer"] == true);
    one.leave();

    // Nobody answers for the user: the question waits.
    let mut two = shared.client("two");
    let script = two.script_when(|script| script["open_questions"].is_array());
    assert_eq!(
        (&script["client"], &script["state"]),
        (&json!("one"), &json!("running"))
    );
    let question = script["open_questions"][0].as_str().unwrap();
    assert!(question.contains("rm -rf build"), "{question}");

    // One who only waits for it can stop doing so.
    let wait = json!({ "id": script["id"] });
    let task = two.start_script_with(wait.clone());
    assert_eq!(two.wait(&task)["status"], "input_required");
    two.request("tasks/cancel", json!({ "taskId": task }));
    assert_eq!(two.wait(&task)["status"], "cancelled");

    // Several are asked, and the first answer counts.
    let mut three = shared.client("three");
    let (task_two, task_three) = (
        two.start_script_with(wait.clone()),
        three.start_script_with(wait.clone()),
    );
    assert_eq!(three.wait(&task_three)["status"], "input_required");
    let state = two.wait(&task_two);
    assert_eq!(state["status"], "input_required");
    two.answer(&task_two, &state, "yes");
    let expected = r#"["hello (prompt 1, small, edit)","permission: yes"]"#;
    for (client, task) in [(&mut two, task_two), (&mut three, task_three)] {
        let start = Instant::now();
        let state = loop {
            let state = client.wait(&task);
            if state["status"] == "completed" {
                break state;
            }
            assert!(start.elapsed() < PATIENCE, "{state}");
        };
        assert_eq!(texts(&state["result"]).0, expected);
    }
    // Later the result is there at once.
    let mut four = shared.client("four");
    assert_eq!(four.overview()["scripts"][0]["state"], "finished");
    let task = four.start_script_with(wait);
    assert_eq!(texts(&four.wait(&task)["result"]).0, expected);
}

#[test]
fn a_client_without_tasks_waits_for_the_script() {
    let shared = Shared::start(&folder());
    let mut one = shared.client("one");
    one.capabilities = json!({});
    let result = one.call(
        "run_script",
        json!({ "code": "return (await ask({ agent: 'fake', prompt: 'hello' })).text" }),
    );
    assert_eq!(
        texts(&result).0,
        "hello (prompt 1, small, edit)",
        "{result}"
    );

    let send = |client: &mut Client, message: Value| {
        writeln!(client.stdin.as_mut().unwrap(), "{message}").unwrap();
    };
    let call = |client: &mut Client| {
        let request = json!({
            "jsonrpc": "2.0", "id": 77, "method": "tools/call",
            "params": { "name": "run_script", "arguments": { "code": "await sleep(1e9)" }, "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": client.name, "version": "1" },
                "io.modelcontextprotocol/clientCapabilities": {},
            } },
        });
        writeln!(client.stdin.as_mut().unwrap(), "{request}").unwrap();
    };
    let running = |overview: &Value| {
        let scripts = overview["scripts"].as_array().unwrap();
        scripts.iter().filter(|s| s["state"] == "running").count()
    };
    // Cancelled, the script ends.
    call(&mut one);
    one.overview_when(|overview| running(overview) == 1);
    let cancel = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 77 } });
    send(&mut one, cancel);
    one.overview_when(|overview| running(overview) == 0);
    // If the client is gone, it goes on.
    call(&mut one);
    one.overview_when(|overview| running(overview) == 1);
    one.leave();
    let mut two = shared.client("two");
    std::thread::sleep(Duration::from_millis(300));
    let overview = two.overview();
    assert_eq!(running(&overview), 1, "{overview}");
    let script = overview["scripts"][2]["id"].clone();
    assert_eq!(
        overview["scripts"][2]["waits_for"],
        json!(["sleep(1000000000)"])
    );
    let cancelled = two.call("cancel_prompt", json!({ "script": script }));
    assert_eq!(
        texts(&cancelled).0,
        format!("Cancelled `{}`.", script.as_str().unwrap())
    );
    two.overview_when(|overview| running(overview) == 0);
}

#[test]
fn many_scripts_run_at_once() {
    let mut client = Client::with_tasks();
    let tasks: Vec<_> = (0..30)
        .map(|n| {
            client.start_script(&format!(
                "let sum = 0; for (let i = 0; i < 1e5; i++) sum += i % 2; await sleep(50); return (await ask({{ agent: 'fake', prompt: 'n{n}' }})).text.split(' ')[0] + sum"
            ))
        })
        .collect();
    for (n, task) in tasks.iter().enumerate() {
        let state = client.wait(task);
        assert_eq!(texts(&state["result"]).0, format!("n{n}50000"), "{state}");
    }
}
