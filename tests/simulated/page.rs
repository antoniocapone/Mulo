//! What our owner can do from the page, and what others cannot.

use std::fs;

use mulo::commands::Request;
use mulo::net::fingerprint;
use mulo::progress::End;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::libraries::WITH_TIMM;
use crate::simulation::{
    Job, Machine, SimulatedNode, done_so_far, introduce, wait_until, wait_until_seen,
};

/// Half a second for each unit.
const JOB: Job = Job {
    run: r#"["train", "1000"]"#,
    work: "kind = \"map\"\nunits = 4",
    limits: "cpus = 4",
    verify: "",
};

/// Its units say how good their results are.
const TRAINING: Job = Job {
    run: r#"["measure", "50"]"#,
    work: "kind = \"rounds\"\nrounds = 2\nunits = 2\nstate = \"state.safetensors\"\n\
           best = \"lowest loss\"",
    ..JOB
};

/// What a browser would do.
pub struct Browser<'a> {
    node: &'a SimulatedNode,
    key: String,
}

impl<'a> Browser<'a> {
    /// Opens the page with the address that `mulo open` would give.
    pub async fn open(node: &'a SimulatedNode) -> Browser<'a> {
        node.serve_the_page().await;
        let mut browser = Browser { node, key: String::new() };
        let address = node.node.page_address();
        let (_, code) = address.split_once("#code=").unwrap();
        browser.key = browser.send("POST", "/key", code).await.unwrap();
        browser
    }

    /// Returns the answer, or the reason why there is none.
    async fn send(&self, method: &str, path: &str, body: &str) -> Result<String, String> {
        let port = self.node.node.network.port();
        let mut connection = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let (key, length) = (&self.key, body.len());
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\
             Authorization: Bearer {key}\r\nContent-Type: application/json\r\n\
             Content-Length: {length}\r\n\r\n{body}"
        );
        connection.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        connection.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let is_good = head.starts_with("HTTP/1.1 200");
        if is_good { Ok(body.into()) } else { Err(body.into()) }
    }

    pub async fn ask(&self, path: &str) -> Value {
        serde_json::from_str(&self.send("GET", path, "").await.unwrap()).unwrap()
    }

    pub async fn status(&self) -> Value {
        self.ask("/status").await
    }

    pub async fn command(&self, request: Value) -> Result<String, String> {
        self.send("POST", "/command", &request.to_string()).await
    }
}

#[tokio::test]
async fn the_page_works_only_for_whoever_has_the_key() {
    let laptop = Machine::named("laptop").start().await;
    let owner = Browser::open(&laptop).await;
    assert_eq!(owner.status().await["name"], "laptop");

    for key in ["", "0123", &"0".repeat(64)] {
        let stranger = Browser { node: &laptop, key: key.into() };
        assert!(stranger.send("GET", "/", "").await.is_ok());
        for path in [
            "/status",
            "/machine",
            "/machines",
            "/lines",
            "/metrics?job=1",
            "/screen?job=1&screen=1",
            "/comparison?job=1",
            "/folder",
            "/manifest?path=/etc/passwd",
            "/candidates?path=/etc/passwd",
            "/candidates?job=1",
        ] {
            assert!(stranger.send("GET", path, "").await.unwrap_err().contains("mulo open"));
        }
        assert!(stranger.command(json!("ShowPeers")).await.is_err());
        assert!(stranger.send("POST", "/key", "0123").await.is_err());
    }
}

#[tokio::test]
async fn a_job_is_chosen_sent_cancelled_and_resumed_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    let manifest = laptop.write_manifest(JOB);

    let folder = manifest.parent().unwrap().display();
    let folder = page.ask(&format!("/folder?path={folder}")).await;
    assert_eq!(
        (&folder["folders"], &folder["manifests"]),
        (&json!(["code"]), &json!(["job.toml"]))
    );
    let plan = page.ask(&format!("/manifest?path={}", manifest.display())).await;
    assert_eq!(plan["work"], json!({"kind": "map", "units": 4, "divide": []}));

    let submit = json!({"manifests": [manifest], "results": plan["results"], "follow": false});
    page.command(json!({"Submit": submit})).await.unwrap();
    let job = laptop.node.jobs.find(1).unwrap();
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    let shown = &page.status().await["jobs"][0];
    assert_eq!(shown["units"][0][0], json!({"worker": "laptop", "is_done": true}));
    assert_eq!((&shown["is_running"], &shown["results"]), (&json!(true), &plan["results"]));

    page.command(json!({"Cancel": {"job": 1}})).await.unwrap();
    assert_eq!(job.progress.wait_for_the_end().await, End::Cancelled);
    let shown = &page.status().await["jobs"][0];
    assert_eq!((&shown["is_running"], &shown["is_done"]), (&json!(false), &json!(false)));

    page.command(json!({"Resume": {"job": 1, "follow": false}})).await.unwrap();
    laptop.node.jobs.find(1).unwrap().progress.wait_for_the_end().await;
    let shown = &page.status().await["jobs"][0];
    assert_eq!((&shown["state"], &shown["is_done"]), (&json!("done"), &json!(true)));
    assert_eq!(shown["manifest"], json!(manifest));
    assert_eq!(shown["log"], json!(format!("{}.log", job.results.display())));
}

#[tokio::test]
async fn a_new_job_is_made_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    let place = tempfile::tempdir().unwrap();
    let folder = place.path().join("cats");
    let answer = page.command(json!({"NewJob": {"folder": folder}})).await.unwrap();
    let manifest = folder.join("job.toml");
    assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), json!([manifest]));

    let plan = page.ask(&format!("/manifest?path={}", manifest.display())).await;
    assert_eq!((&plan["name"], &plan["folder"]), (&json!("cats"), &json!(folder)));
    assert_eq!(plan["work"]["best"], "lowest loss");
}

#[tokio::test]
async fn our_owner_sees_how_well_a_training_is_going() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    laptop.submit(Job { run: r#"["infer", "10"]"#, ..JOB }).await.unwrap();
    laptop.submit(TRAINING).await.unwrap();
    let jobs = &page.status().await["jobs"];
    assert_eq!((&jobs[0]["number"], &jobs[0]["has_metrics"]), (&json!(2), &json!(true)));
    assert_eq!((&jobs[1]["number"], &jobs[1]["has_metrics"]), (&json!(1), &json!(false)));
    let best = jobs[0]["best"].as_str().unwrap();
    assert!(best.starts_with("round 1, whose loss is 0."), "{best}");
    assert_eq!(jobs[1]["best"], json!(null));

    let metrics = page.ask("/metrics?job=2").await;
    assert_eq!(metrics["names"], json!(["loss"]));
    let rows = metrics["rows"].as_array().unwrap();
    let losses: Vec<f64> = rows.iter().map(|row| row["values"][0].as_f64().unwrap()).collect();
    let places: Vec<_> = rows.iter().map(|row| (&row["round"], &row["unit"])).collect();
    let (zero, one) = (&json!(0), &json!(1));
    assert_eq!(places, [(zero, zero), (zero, one), (one, zero), (one, one)]);
    assert!(losses[0].max(losses[1]) > losses[2].max(losses[3]), "{losses:?}");

    let shown = laptop.command(Request::ShowMetrics { jobs: vec![2] }).await.unwrap();
    assert_eq!(shown.lines().count(), 5);
    assert!(shown.starts_with("round  unit "), "{shown}");
    let advice = laptop.command(Request::ShowMetrics { jobs: vec![1] }).await.unwrap_err();
    assert!(advice.contains("job 1 has left no metrics yet"), "{advice}");
    assert!(advice.contains("/out/metrics.json"), "{advice}");
}

#[tokio::test]
async fn our_owner_sees_every_round_of_several_jobs_next_to_each_other() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    for _ in 0..3 {
        laptop.submit(TRAINING).await.unwrap();
    }
    let metrics = page.ask("/metrics?job=2&others=3,1").await;
    let rows = metrics["rows"].as_array().unwrap();
    let places: Vec<_> = rows.iter().map(|row| json!([row["job"], row["round"]])).collect();
    let expected = [2, 3, 1].map(|job| [0, 0, 1, 1].map(|round| json!([job, round])));
    assert_eq!(places, expected.concat());

    for (others, problem) in [("9", "there is no job 9"), ("1,x", "\"x\" is no job")] {
        let address = format!("/metrics?job=2&others={others}");
        let error = page.send("GET", &address, "").await.unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
}

#[tokio::test]
async fn the_page_says_which_jobs_another_one_has_to_wait_for() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    let first = laptop.start_job(Job { verify: "[inputs]\nold = \"code\"", ..JOB });
    let next = first.path.with_file_name("next.toml");
    let text = fs::read_to_string(&first.path).unwrap();
    fs::write(&next, text.replace("old = \"code\"", "new = \"job.toml/unit-0\"")).unwrap();

    let plan = page.ask(&format!("/manifest?path={}", next.display())).await;
    assert_eq!(plan["waits_for"], json!([1]));
    let request = json!({"Submit": {"manifests": [next], "follow": false}});
    page.command(request).await.unwrap();
    let second = laptop.node.jobs.find(2).unwrap();
    wait_until("the second to wait", || second.describe() == "waiting for job 1").await;
    assert_eq!(page.status().await["jobs"][0]["state"], "waiting for job 1");
}

#[tokio::test]
async fn the_page_says_what_each_job_does_otherwise_than_the_one_before() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    for rounds in ["rounds = 2", "rounds = 1", "rounds = 3"] {
        let work = TRAINING.work.replace("rounds = 2", rounds);
        laptop.submit(Job { work: &work, ..TRAINING }).await.unwrap();
    }
    let change = |from, to, change| {
        let title = format!("What changes from job {from} to job {to}:");
        json!({"title": title, "changes": [change]})
    };
    let (second, third) = ("rounds: 1 instead of 2", "rounds: 3 instead of 1");
    let expected = json!([change(1, 2, second), change(2, 3, third)]);
    for address in ["/comparison?job=2&others=1,3", "/comparison?job=3&others=2,1"] {
        assert_eq!(page.ask(address).await, expected);
    }
    assert_eq!(page.ask("/comparison?job=2").await, json!([]));
}

#[tokio::test]
async fn the_machines_for_a_job_are_chosen_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let page = Browser::open(&laptop).await;
    let code = fingerprint(pc.node.id);
    let manifests = [laptop.write_manifest(JOB)];
    let submit = json!({"manifests": manifests, "on": [&code], "follow": false});
    page.command(json!({"Submit": submit})).await.unwrap();

    let job = laptop.node.jobs.find(1).unwrap();
    wait_until("the first result", || done_so_far(&job) >= 1).await;
    let shown = &page.status().await["jobs"][0];
    assert_eq!(shown["only_on"], json!([{"name": "pc", "fingerprint": code}]));
    assert_eq!(shown["units"][0][0], json!({"worker": "pc", "is_done": true}));

    page.command(json!({"Cancel": {"job": 1}})).await.unwrap();
    page.command(json!({"Resume": {"job": 1, "on": [], "follow": false}})).await.unwrap();
    assert_eq!(page.status().await["jobs"][0]["only_on"], json!([]));
    let job = laptop.wait_for(1).await.unwrap();
    // It may have done nothing but repeat the units of the pc.
    assert!(job.has_shown("on laptop: "), "{:?}", job.lines);
}

#[tokio::test]
async fn our_owner_sees_what_each_machine_could_do_before_sending_a_job() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::fast("pc").start().await;
    introduce(&laptop, &pc).await;
    let page = Browser::open(&laptop).await;
    let address = format!("/candidates?path={}", laptop.write_manifest(TRAINING).display());

    let whole = page.ask(&format!("{address}&units=1")).await;
    let code = fingerprint(pc.node.id);
    let first = json!({
        "name": "pc", "fingerprint": code, "can_run_it": true, "has_time_now": true,
        "words": "free, 20 times as fast as this machine",
    });
    assert_eq!((&whole["machines"][0], &whole["choice"]), (&first, &json!(code)));
    let as_it_is = page.ask(&address).await;
    assert_eq!(as_it_is["choice"], json!(null), "its two units go to both");

    for (address, explanation) in [
        ("/candidates?path=job.toml", "the whole path"),
        ("/candidates?job=7", "there is no job 7"),
    ] {
        let error = page.send("GET", address, "").await.unwrap_err();
        assert!(error.contains(explanation), "{error}");
    }
}

#[tokio::test]
async fn a_training_is_sent_whole_from_the_page_and_moved_while_it_runs() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let page = &Browser::open(&laptop).await;
    let wait_to_see_it_on = |machine: &'static str| {
        let look = move || async move {
            let job = &page.status().await["jobs"][0];
            job["runs_on"] == json!([machine]) && job["only_on"][0]["name"] == machine
        };
        wait_until_seen("the job to run there", look)
    };
    let [here, there] = [&laptop, &pc].map(|machine| [fingerprint(machine.node.id)]);

    // Its manifest splits it into two, and each round would take minutes.
    let endless = Job { run: r#"["train", "1000000"]"#, ..TRAINING };
    let manifests = [laptop.write_manifest(endless)];
    let submit = json!({"manifests": manifests, "on": here, "units": 1, "follow": false});
    page.command(json!({"Submit": submit})).await.unwrap();
    wait_to_see_it_on("laptop").await;
    assert_eq!(page.status().await["jobs"][0]["units_per_round"], 1);
    let machines = &page.ask("/candidates?job=1").await["machines"];
    let words: Vec<_> = machines.as_array().unwrap().iter().map(|one| &one["words"]).collect();
    assert!(words.contains(&&json!("it is there now")), "{words:?}");

    page.command(json!({"Move": {"job": 1, "on": there}})).await.unwrap();
    wait_to_see_it_on("pc").await;
}

#[tokio::test]
async fn the_name_of_this_machine_is_changed_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    page.command(json!({"Rename": {"name": "old laptop"}})).await.unwrap();
    assert_eq!(page.status().await["name"], "old laptop");
    let advice = page.command(json!({"Rename": {"name": ""}})).await.unwrap_err();
    assert!(advice.contains("write a name that others can read"), "{advice}");
}

#[tokio::test]
async fn a_machine_is_given_a_nickname_from_the_page() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let page = &Browser::open(&laptop).await;
    let names = || async move {
        let peer = &page.status().await["peers"][0];
        (peer["name"].clone(), peer["own_name"].clone())
    };
    assert_eq!(names().await, (json!("pc"), json!(null)));
    let code = fingerprint(pc.node.id);
    page.command(json!({"Nickname": {"machine": code, "nickname": "attic"}})).await.unwrap();
    assert_eq!(names().await, (json!("attic"), json!("pc")));
    page.command(json!({"Nickname": {"machine": code, "nickname": null}})).await.unwrap();
    assert_eq!(names().await, (json!("pc"), json!(null)));
}

#[tokio::test]
async fn the_page_shows_who_is_using_this_machine() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let page = Browser::open(&pc).await;
    assert_eq!(page.status().await["guests"], json!([]));

    laptop.start_job(JOB);
    wait_until("the unit to start", || !pc.node.queue.units_of_others().is_empty()).await;
    let guest = &page.status().await["guests"][0];
    assert_eq!((&guest["name"], &guest["cpus"]), (&json!("laptop"), &json!(4)));
}

#[tokio::test]
async fn an_owner_sees_on_the_page_who_would_like_to_bring_a_library_and_allows_it() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let (sender, owner) = (Browser::open(&laptop).await, Browser::open(&pc).await);

    let manifest = laptop.write_manifest(WITH_TIMM);
    let plan = sender.ask(&format!("/manifest?path={}", manifest.display())).await;
    assert_eq!(plan["libraries"], json!(["timm==1.0.32"]));
    assert_eq!(owner.status().await["wishes"], json!([]));

    laptop.submit(WITH_TIMM).await.unwrap();
    let wish = json!({"name": "laptop", "libraries": ["timm"]});
    assert_eq!(owner.status().await["wishes"], json!([wish]));

    owner.command(json!({"Share": {"allow": ["timm"]}})).await.unwrap();
    let status = owner.status().await;
    assert_eq!(status["wishes"], json!([]));
    assert_eq!(status["lending"]["libraries"], json!(["timm"]));
}

#[tokio::test]
async fn the_page_shows_when_each_owner_takes_the_machine_back() {
    let laptop = Machine::named("laptop").start().await;
    let pc = Machine::named("pc").start().await;
    introduce(&laptop, &pc).await;
    let (ours, theirs) = (Browser::open(&laptop).await, Browser::open(&pc).await);
    let ours = &ours;
    let wait_to_see = |is_right: fn(&Value) -> bool| {
        let look = move || async move { is_right(&ours.status().await["peers"][0]["state"]) };
        wait_until_seen("the news about the pc", look)
    };

    theirs.command(json!({"Share": {"stop_in": "10m"}})).await.unwrap();
    let lending = &theirs.status().await["lending"];
    let time = lending["stops_at"].as_str().unwrap();
    assert_eq!((time.len(), &time[2..3]), (5, ":"), "{time}");
    assert_eq!((&lending["is_open"], &lending["is_taken_back"]), (&json!(true), &json!(false)));
    wait_to_see(|state| state["is"] == "connected" && state["until"].is_string()).await;

    theirs.command(json!({"Share": {"stop_in": "0s"}})).await.unwrap();
    let lending = &theirs.status().await["lending"];
    assert_eq!((&lending["is_open"], &lending["is_taken_back"]), (&json!(false), &json!(true)));
    assert_eq!((&lending["stops_at"], &lending["hours"]), (&json!(null), &json!("always")));
    wait_to_see(|state| *state == json!({"is": "resting"})).await;

    theirs.command(json!({"Share": {"hours": "always"}})).await.unwrap();
    let lending = &theirs.status().await["lending"];
    assert_eq!((&lending["is_open"], &lending["is_taken_back"]), (&json!(true), &json!(false)));
    wait_to_see(|state| *state == json!({"is": "connected", "until": null})).await;
}

#[tokio::test]
async fn a_change_from_the_page_takes_effect_and_a_mistake_is_explained() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    let manifest = laptop.write_manifest(JOB);
    let changes = json!({"cpus": 2, "hours": "never", "alone": "8h"});
    page.command(json!({"Share": changes})).await.unwrap();
    let lending = &page.status().await["lending"];
    assert_eq!((&lending["cpus"], &lending["hours"]), (&json!(2), &json!("never")));
    assert_eq!(lending["alone"], json!("8h"));
    assert_eq!(lending["is_open"], json!(false));

    let mistakes = [
        (json!({"Share": {"hours": "8-8"}}), "\"8-8\" is not clear"),
        (json!({"Share": {"alone": "a week"}}), "\"a week\" is not clear"),
        (json!({"Share": {"cpus": 64}}), "this machine has only 4 CPUs"),
        (json!({"Share": {"allow": ["timm==1.0.32"]}}), "without a version"),
        (json!({"Cancel": {"job": 7}}), "there is no job 7"),
        (json!({"Trust": {"node": "17f2"}}), "\"17f2\" is too short"),
        (json!({"Submit": {"manifests": ["job.toml"], "follow": false}}), "the whole path"),
        (json!({"NewJob": {"folder": "cats"}}), "the whole path"),
        (json!({"OpenFiles": {"manifest": "/etc/passwd"}}), "/etc/passwd is not a job"),
        (
            json!({"Submit": {"manifests": [manifest], "on": ["tablet"], "follow": false}}),
            "you trust no machine called \"tablet\": you can choose laptop",
        ),
    ];
    for (request, explanation) in mistakes {
        let error = page.command(request).await.unwrap_err();
        assert!(error.contains(explanation), "{error}");
    }
}
