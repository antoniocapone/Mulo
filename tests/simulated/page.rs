//! What our owner can do from the page, and what others cannot.

use mulo::progress::End;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::simulation::{Job, Machine, SimulatedNode, introduce, wait_until};

/// Half a second for each unit.
const JOB: Job = Job {
    run: r#"["train", "1000"]"#,
    work: "kind = \"map\"\nunits = 4",
    limits: "cpus = 4",
    verify: "",
};

/// What a browser would do.
struct Browser<'a> {
    node: &'a SimulatedNode,
    key: String,
}

impl<'a> Browser<'a> {
    /// Opens the page with the address that `mulo open` would give.
    async fn open(node: &'a SimulatedNode) -> Browser<'a> {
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

    async fn status(&self) -> Value {
        serde_json::from_str(&self.send("GET", "/status", "").await.unwrap()).unwrap()
    }

    async fn command(&self, request: Value) -> Result<String, String> {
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
        for path in ["/status", "/folder", "/manifest?path=/etc/passwd"] {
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

    let folder = format!("/folder?path={}", manifest.parent().unwrap().display());
    let folder: Value =
        serde_json::from_str(&page.send("GET", &folder, "").await.unwrap()).unwrap();
    assert_eq!(
        (&folder["folders"], &folder["manifests"]),
        (&json!(["code"]), &json!(["job.toml"]))
    );
    let plan = format!("/manifest?path={}", manifest.display());
    let plan: Value = serde_json::from_str(&page.send("GET", &plan, "").await.unwrap()).unwrap();
    assert_eq!(plan["work"], json!({"kind": "map", "units": 4}));
    assert_eq!(plan["problem_here"], json!(null));

    let submit = json!({"manifest": manifest, "results": plan["results"], "follow": false});
    page.command(json!({"Submit": submit})).await.unwrap();
    let job = laptop.node.jobs.find(1).unwrap();
    wait_until("the first result", || job.describe() == "1 of 4 units done").await;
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
async fn a_change_from_the_page_takes_effect_and_a_mistake_is_explained() {
    let laptop = Machine::named("laptop").start().await;
    let page = Browser::open(&laptop).await;
    page.command(json!({"Share": {"cpus": 2, "hours": "never"}})).await.unwrap();
    let lending = &page.status().await["lending"];
    assert_eq!((&lending["cpus"], &lending["hours"]), (&json!(2), &json!("never")));
    assert_eq!(lending["is_open"], json!(false));

    let mistakes = [
        (json!({"Share": {"hours": "8-8"}}), "\"8-8\" is not clear"),
        (json!({"Share": {"cpus": 64}}), "this machine has only 4 CPUs"),
        (json!({"Cancel": {"job": 7}}), "there is no job 7"),
        (json!({"Trust": {"node": "17f2"}}), "\"17f2\" is too short"),
        (json!({"Submit": {"manifest": "job.toml", "follow": false}}), "the whole path"),
    ];
    for (request, explanation) in mistakes {
        let error = page.command(request).await.unwrap_err();
        assert!(error.contains(explanation), "{error}");
    }
}
