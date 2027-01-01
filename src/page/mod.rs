//! Serves the page with which our owner uses the node from a browser.
//!
//! The page itself is in the folder `page`. It asks for the node's status every
//! second, and sends the same commands as the terminal. `access.rs` decides who
//! may use it, and `chooser.rs` helps to find a job to send.

use std::collections::BTreeMap;
use std::iter;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Query, Request, State};
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue,
};
use axum::http::{StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::candidates::{self, Candidates};
use crate::cleaning::{self, Cleanable};
use crate::commands;
use crate::metrics::Table;
use crate::net::line::{self, TestedLine};
use crate::node::Node;
use crate::ranking::{self, Ranking};
use crate::recipe::Comparison;
use crate::statistics;
use crate::status::{self, Status};
use access::OwnerOnly;

pub mod access;
mod chooser;

/// The files of the page, which are inside the program.
const FILES: [(&str, &str, &str); 25] = [
    ("/", "text/html", include_str!("../../page/index.html")),
    ("/style.css", "text/css", include_str!("../../page/style.css")),
    ("/icon.svg", "image/svg+xml", include_str!("../../page/icon.svg")),
    ("/app.js", "text/javascript", include_str!("../../page/app.js")),
    ("/node.js", "text/javascript", include_str!("../../page/node.js")),
    ("/draw.js", "text/javascript", include_str!("../../page/draw.js")),
    ("/question.js", "text/javascript", include_str!("../../page/question.js")),
    ("/memory.js", "text/javascript", include_str!("../../page/memory.js")),
    ("/name.js", "text/javascript", include_str!("../../page/name.js")),
    ("/lend.js", "text/javascript", include_str!("../../page/lend.js")),
    ("/machines.js", "text/javascript", include_str!("../../page/machines.js")),
    ("/statistics.js", "text/javascript", include_str!("../../page/statistics.js")),
    ("/lines.js", "text/javascript", include_str!("../../page/lines.js")),
    ("/wishes.js", "text/javascript", include_str!("../../page/wishes.js")),
    ("/send.js", "text/javascript", include_str!("../../page/send.js")),
    ("/chooser.js", "text/javascript", include_str!("../../page/chooser.js")),
    ("/where.js", "text/javascript", include_str!("../../page/where.js")),
    ("/archive.js", "text/javascript", include_str!("../../page/archive.js")),
    ("/jobs.js", "text/javascript", include_str!("../../page/jobs.js")),
    ("/metrics.js", "text/javascript", include_str!("../../page/metrics.js")),
    ("/ranking.js", "text/javascript", include_str!("../../page/ranking.js")),
    ("/chart.js", "text/javascript", include_str!("../../page/chart.js")),
    ("/terminal.js", "text/javascript", include_str!("../../page/terminal.js")),
    ("/colours.js", "text/javascript", include_str!("../../page/colours.js")),
    ("/credits.js", "text/javascript", include_str!("../../page/credits.js")),
];

/// The browser must not run anything that is not one of our files, nor show the
/// page inside another one.
const ONLY_OUR_FILES: &str = "default-src 'self'; frame-ancestors 'none'";

const HOW_TO_OPEN: &str =
    "To use this page, run \"mulo open\". The address that it gives works once, and for a minute";

/// What went wrong, for our owner to read.
type Refusal = (StatusCode, String);

/// Serves the page until the node stops.
pub async fn serve(node: Arc<Node>, browsers: OwnerOnly) -> Result<()> {
    let only_with_the_key = middleware::from_fn_with_state(node.clone(), ask_for_the_key);
    let app = Router::new()
        .route("/status", get(show_status))
        .route("/machine", get(describe_this_machine))
        .route("/machines", get(describe_all_machines))
        .route("/lines", get(test_lines))
        .route("/metrics", get(show_metrics))
        .route("/ranking", get(show_ranking))
        .route("/cleanable", get(show_cleanable))
        .route("/screen", get(show_screen))
        .route("/comparison", get(compare_recipes))
        .route("/folder", get(chooser::show_folder))
        .route("/manifest", get(chooser::show_manifest))
        .route("/candidates", get(show_candidates))
        .route("/command", post(carry_out))
        .route_layer(only_with_the_key)
        // Everything from here on can be seen without the key.
        .route("/key", post(give_key))
        .fallback(show_file)
        .layer(middleware::map_response(protect))
        .with_state(node);
    Ok(axum::serve(browsers, app).await?)
}

async fn ask_for_the_key(State(node): State<Arc<Node>>, request: Request, next: Next) -> Response {
    let header = request.headers().get(AUTHORIZATION).and_then(|value| value.to_str().ok());
    let key = header.and_then(|value| value.strip_prefix("Bearer "));
    if key.is_some_and(|key| node.access.is_key(key)) {
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, HOW_TO_OPEN).into_response()
    }
}

async fn protect(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(CONTENT_SECURITY_POLICY, HeaderValue::from_static(ONLY_OUR_FILES));
    // The files change when the node is updated, and the rest is private.
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn show_file(address: Uri) -> Response {
    match FILES.iter().find(|(path, ..)| *path == address.path()) {
        Some((_, kind, content)) => ([(CONTENT_TYPE, *kind)], *content).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn give_key(State(node): State<Arc<Node>>, code: String) -> Result<String, Refusal> {
    let refusal = || (StatusCode::UNAUTHORIZED, HOW_TO_OPEN.into());
    node.access.redeem(&code).ok_or_else(refusal)
}

#[derive(Deserialize)]
struct Wanted {
    /// The job whose lines are wanted too.
    lines_of: Option<u32>,
    /// The words of the jobs that our owner is looking for.
    #[serde(default)]
    search: String,
}

async fn show_status(
    State(node): State<Arc<Node>>,
    Query(wanted): Query<Wanted>,
) -> Result<Json<Status>, Refusal> {
    status::status(&node, wanted.lines_of, &wanted.search).map(Json).map_err(refuse)
}

/// What others see of this machine.
async fn describe_this_machine(State(node): State<Arc<Node>>) -> Json<Vec<String>> {
    Json(statistics::ask(&node, node.id).await)
}

async fn describe_all_machines(
    State(node): State<Arc<Node>>,
) -> Json<BTreeMap<String, Vec<String>>> {
    Json(statistics::ask_everyone(&node).await)
}

/// Takes a few seconds for each machine.
async fn test_lines(State(node): State<Arc<Node>>) -> Json<Vec<TestedLine>> {
    Json(line::test_all(&node, node.network.connected()).await)
}

/// A job that is here, or a manifest that our owner may send.
#[derive(Deserialize)]
struct Subject {
    job: Option<u32>,
    #[serde(default)]
    path: PathBuf,
    /// How many units our owner wants, if not those of the manifest.
    units: Option<u32>,
    /// Whether it would come before their other jobs.
    #[serde(default)]
    first: bool,
}

/// What each machine could do for a job.
async fn show_candidates(
    State(node): State<Arc<Node>>,
    Query(Subject { job, path, units, first }): Query<Subject>,
) -> Result<Json<Candidates>, Refusal> {
    let find = async {
        match job {
            Some(number) => candidates::for_job(&node, &*node.jobs.find(number)?).await,
            None => candidates::for_manifest(&node, &path, units, first).await,
        }
    };
    find.await.map(Json).map_err(refuse)
}

#[derive(Deserialize)]
struct Chosen {
    job: u32,
    /// Those to compare it with, such as "12,13".
    #[serde(default)]
    others: String,
}

impl Chosen {
    /// The job itself comes first.
    fn all(&self) -> Result<Vec<u32>, Refusal> {
        let others = self.others.split(',').filter(|number| !number.is_empty());
        let read = |number: &str| number.parse().with_context(|| format!("\"{number}\" is no job"));
        iter::once(Ok(self.job)).chain(others.map(read)).collect::<Result<_>>().map_err(refuse)
    }
}

async fn show_metrics(
    State(node): State<Arc<Node>>,
    Query(chosen): Query<Chosen>,
) -> Result<Json<Table>, Refusal> {
    commands::metrics_of(&node, &chosen.all()?).await.map(Json).map_err(refuse)
}

/// All attempts at the same job as this one, the best first.
async fn show_ranking(
    State(node): State<Arc<Node>>,
    Query(chosen): Query<Chosen>,
) -> Result<Json<Ranking>, Refusal> {
    let job = node.jobs.find(chosen.job).map_err(refuse)?;
    ranking::of(&node, &job.path).map(Json).map_err(refuse)
}

/// The jobs whose results can be deleted, and how much space they take.
async fn show_cleanable(State(node): State<Arc<Node>>) -> Result<Json<Vec<Cleanable>>, Refusal> {
    cleaning::find(&node).await.map(Json).map_err(refuse)
}

/// What our owner watches, and what of it is on the page already.
#[derive(Deserialize)]
struct Watched {
    job: u32,
    screen: usize,
    /// Where the lines on the page come from, if there are any.
    id: Option<u32>,
    /// How many of them our owner has seen.
    #[serde(default)]
    seen: usize,
}

/// What is new on a screen, and what the page has to say about it next time.
#[derive(Serialize)]
struct News {
    lines: Vec<String>,
    /// Those that the script can still change. They replace the ones of before.
    unfinished: Vec<String>,
    id: u32,
    seen: usize,
}

/// What is new on a screen of a job. If the page shows another one, that is everything.
async fn show_screen(
    State(node): State<Arc<Node>>,
    Query(Watched { job, screen, id, seen }): Query<Watched>,
) -> Result<Json<News>, Refusal> {
    let find = || node.jobs.find(job)?.terminal.find(screen);
    let screen = find().map_err(refuse)?.screen;
    let (update, seen) = screen.after(if id == Some(screen.id) { seen } else { 0 });
    let lines = update.lines_with_gap().collect();
    Ok(Json(News { lines, unfinished: update.unfinished, id: screen.id, seen }))
}

/// What changes from each of these jobs to the next that was sent.
async fn compare_recipes(
    State(node): State<Arc<Node>>,
    Query(chosen): Query<Chosen>,
) -> Result<Json<Vec<Comparison>>, Refusal> {
    let mut jobs = chosen.all()?;
    jobs.sort_unstable();
    commands::compare_recipes(&node, &jobs).await.map(Json).map_err(refuse)
}

/// Does the same as a command given from the terminal, and returns the same
/// lines.
async fn carry_out(
    State(node): State<Arc<Node>>,
    Json(request): Json<serde_json::Value>,
) -> Result<Json<Vec<String>>, Refusal> {
    let request = serde_json::from_value(request).map_err(|error| refuse(error.into()))?;
    commands::answer(&node, request).await.map(Json).map_err(refuse)
}

fn refuse(error: anyhow::Error) -> Refusal {
    (StatusCode::BAD_REQUEST, format!("{error:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything between `start` and the next quotation mark.
    fn quoted_after<'a>(text: &'a str, start: &str) -> Vec<&'a str> {
        text.split(start).skip(1).map(|rest| rest.split('"').next().unwrap()).collect()
    }

    #[test]
    fn every_file_that_the_page_mentions_is_served() {
        let mentioned = FILES.iter().flat_map(|(_, _, content)| {
            let starts = ["src=\"/", "href=\"/", "from \"./"];
            starts.into_iter().flat_map(|start| quoted_after(content, start))
        });
        let mentioned: Vec<&str> = mentioned.collect();
        assert!(mentioned.len() > 5, "{mentioned:?}");
        for name in mentioned {
            let path = format!("/{name}");
            assert!(FILES.iter().any(|(served, ..)| *served == path), "{path} is not served");
        }
    }
}
