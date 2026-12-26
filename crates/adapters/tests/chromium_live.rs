//! Real Rust CDP adapter against an owned, disposable browser and loopback HTTP fixture.
use futures_util::FutureExt;
use semwright_adapters::chromium::{BrowserConfig, Chromium};
use semwright_backend_api::{Backend, Context};
use semwright_policy::FilesystemGrant;
use semwright_types::{ErrorCode, NativeTarget};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Canonical grant root in the spelling the platform accepts: Windows confinement refuses the
/// `\\?\` form that `canonicalize` returns there, so strip it for ordinary drive paths.
fn canonical_directory(path: &Path) -> TestResult<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(text) = canonical.to_str()
        && let Some(stripped) = text.strip_prefix(r"\\?\")
        && stripped.as_bytes().get(1) == Some(&b':')
    {
        return Ok(PathBuf::from(stripped));
    }
    Ok(canonical)
}

fn executable_sha256(path: &Path) -> TestResult<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

async fn fixture(stop: CancellationToken, requests: Arc<Mutex<Vec<String>>>) -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        loop {
            let accepted =
                tokio::select! {_=stop.cancelled()=>break,result=listener.accept()=>result};
            let Ok((mut stream, _)) = accepted else {
                break;
            };
            let requests = requests.clone();
            // The browser opens connections ahead of need and may leave them idle, so none of
            // them may hold up the one that carries a request.
            tokio::spawn(async move {
                let mut bytes = [0u8; 8192];
                let size =
                    match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut bytes))
                        .await
                    {
                        Ok(Ok(size)) => size,
                        _ => return,
                    };
                let line = String::from_utf8_lossy(&bytes[..size])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                requests.lock().await.push(line.clone());
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                if path == "/large-file" {
                    let body = vec![b'x'; 128 * 1024];
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=large.bin\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(headers.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    return;
                }
                let body = match path {
                    "/frames" => {
                        "<!doctype html><title>Frames</title><div id='stable'>Stable</div><iframe src='/frame-a'></iframe>"
                    }
                    "/frame-a" => {
                        "<!doctype html><p>Frame A</p><a href='/frame-b' aria-label='Next Frame'>Next Frame</a>"
                    }
                    "/frame-b" => "<!doctype html><p>Frame B</p>",
                    "/popup" => "<!doctype html><title>Semwright Popup</title><p>Popup ready</p>",
                    _ => {
                        "<!doctype html><title>Semwright fixture</title><form action='/done'><label>Name<input id='name' name='name' aria-label='Name'></label><label><input id='remember' type='checkbox' aria-label='Remember me'>Remember me</label><label>Country<select id='country' aria-label='Country'><option>Mexico</option><option>Canada</option></select></label><label>Upload<input id='upload' type='file' aria-label='Upload'></label><button id='submit'>Submit</button></form><div id='editor' role='textbox' aria-label='Editor' contenteditable='true'>Draft</div><button id='dialog' onclick=\"confirm('Confirm semantic action')\">Open dialog</button><button id='late' hidden>Loaded later</button><script>setTimeout(()=>document.getElementById('late').hidden=false,150);for(const type of ['mousedown','mouseup','click','submit'])addEventListener(type,e=>{document.title=(document.title+' '+type+':'+(e.target.id||e.target.nodeName)).slice(-400)},true)</script><div id='shadow-host'><template shadowrootmode='open'><button id='shadow-save'>Shadow Save</button></template></div><div id='drag-source' draggable='true' aria-label='Drag source' style='width:96px;height:32px'>Drag source</div><div id='drag-target' aria-label='Drag target' style='width:96px;height:32px'>Drag target</div><div aria-hidden='true' style='height:2400px'></div><a id='popup' target='_blank' href='/popup'>Open popup</a><a id='download' href='/file' download='fixture.txt'>Download</a><a id='large-download' href='/large-file' download='large.bin'>Large Download</a>"
                    }
                };
                // The page after the form has the same content under its own title, so a test can
                // tell which of the two the tab shows.
                let body = if path.starts_with("/done") {
                    body.replacen("Semwright fixture", "Semwright submitted", 1)
                } else {
                    body.to_owned()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    Ok(origin)
}

async fn cross_origin_frame_fixture(stop: CancellationToken) -> TestResult<(String, String)> {
    let child_listener = TcpListener::bind("127.0.0.2:0").await?;
    let child_origin = format!("http://{}", child_listener.local_addr()?);
    let child_stop = stop.clone();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _=child_stop.cancelled()=>break,
                result=child_listener.accept()=>result
            };
            let Ok((mut stream, _)) = accepted else { break };
            let mut bytes = [0u8; 4096];
            let size =
                match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut bytes)).await {
                    Ok(Ok(size)) => size,
                    _ => continue,
                };
            let request = String::from_utf8_lossy(&bytes[..size]);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("/");
            let body = if path == "/oopif-b" {
                "<!doctype html><title>OOPIF B</title><p>Cross Frame B</p><input aria-label='Cross Name B'>"
            } else {
                "<!doctype html><title>OOPIF A</title><p>Cross Frame A</p><input aria-label='Cross Name A'><a href='/oopif-b' aria-label='Next Cross Frame'>Next Cross Frame</a>"
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });

    let parent_listener = TcpListener::bind("127.0.0.1:0").await?;
    let parent_origin = format!("http://{}", parent_listener.local_addr()?);
    let child_url = format!("{child_origin}/oopif-a");
    let parent_stop = stop.clone();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _=parent_stop.cancelled()=>break,
                result=parent_listener.accept()=>result
            };
            let Ok((mut stream, _)) = accepted else { break };
            let mut bytes = [0u8; 4096];
            let size =
                match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut bytes)).await {
                    Ok(Ok(size)) => size,
                    _ => continue,
                };
            if size == 0 {
                continue;
            }
            let body = format!(
                "<!doctype html><title>OOPIF Parent</title><div id='stable-parent'>Parent stable</div><iframe src='{child_url}'></iframe>"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    Ok((parent_origin, child_origin))
}

fn target(value: &Value) -> TestResult<NativeTarget> {
    Ok(serde_json::from_value(value["$ref"].clone())?)
}
async fn query(
    browser: &Chromium,
    ctx: &Context,
    tab: &NativeTarget,
    selector: &str,
) -> TestResult<NativeTarget> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let result = browser
                .execute(
                    ctx,
                    "browser.dom.query",
                    &json!({"_target":tab,"selector":selector}),
                )
                .await;
            if let Ok(value) = result
                && value["count"] == 1
            {
                return target(&value["matches"][0]["ref"]);
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await?
}

async fn semantic_query(
    browser: &Chromium,
    ctx: &Context,
    target_ref: &NativeTarget,
    role: &str,
    name: &str,
) -> TestResult<NativeTarget> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let result = browser
                .execute(
                    ctx,
                    "browser.semantic.query",
                    &json!({
                        "_target":target_ref,
                        "role":role,
                        "name":name,
                        "exact_name":true,
                        "max_results":8,
                        "depth":16
                    }),
                )
                .await;
            if let Ok(value) = result
                && value["count"] == 1
                && !value["matches"][0]["ref"].is_null()
            {
                return target(&value["matches"][0]["ref"]);
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await?
}

/// Waits until a tab shows the page whose title starts with `title`. History commands act on the
/// page that is showing, so sending one before the last navigation arrives goes to a wrong page.
async fn page_shown(browser: &Chromium, ctx: &Context, title: &str) -> TestResult {
    let mut tabs = Value::Null;
    let shown = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(value) = browser.execute(ctx, "browser.tab.list", &json!({})).await {
                tabs = value;
            }
            if tabs["tabs"].as_array().is_some_and(|rows| {
                rows.iter().any(|row| {
                    row["title"]
                        .as_str()
                        .is_some_and(|shown| shown.starts_with(title))
                })
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await;
    if shown.is_err() {
        return Err(format!("no tab shows the page \"{title}\"; tabs: {tabs}").into());
    }
    Ok(())
}

async fn frame_by_origin(
    browser: &Chromium,
    ctx: &Context,
    tab: &NativeTarget,
    origin: &str,
) -> TestResult<NativeTarget> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(value) = browser
                .execute(ctx, "browser.frame.list", &json!({"_target":tab}))
                .await
                && let Some(row) = value["frames"].as_array().and_then(|rows| {
                    rows.iter()
                        .find(|row| row["url_origin"].as_str() == Some(origin))
                })
                && row["allowed_origin"] == true
            {
                return target(&row["ref"]);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await?
}

async fn exercise(
    browser: &Chromium,
    ctx: &Context,
    origin: &str,
    requests: &Arc<Mutex<Vec<String>>>,
) -> TestResult<PathBuf> {
    assert!(
        !browser
            .probe()
            .await
            .iter()
            .any(|f| f.capability == "browser.running" && f.usable())
    );
    browser
        .execute(ctx, "browser.launch", &json!({"headless":true}))
        .await?;
    assert!(
        browser
            .probe()
            .await
            .iter()
            .any(|f| f.capability == "browser.running" && f.usable())
    );
    let opened = browser
        .execute(
            ctx,
            "browser.tab.open",
            &json!({"url":format!("{origin}/")}),
        )
        .await?;
    let tab = target(&opened["ref"])?;
    let semantic = browser
        .execute(
            ctx,
            "browser.semantic.snapshot",
            &json!({"_target":tab,"depth":16,"max_nodes":256}),
        )
        .await?;
    assert_eq!(semantic["source"], "cdp_accessibility_tree");
    assert_eq!(semantic["arbitrary_javascript"], false);
    let semantic_nodes = semantic["nodes"]
        .as_array()
        .ok_or("semantic nodes missing")?;
    assert!(
        semantic_nodes
            .iter()
            .any(|row| row["role"] == "textbox" && row["name"] == "Name")
    );
    assert!(
        semantic_nodes
            .iter()
            .any(|row| row["role"] == "button" && row["name"] == "Shadow Save")
    );

    let scrolled_down = browser
        .execute(
            ctx,
            "browser.page.scroll",
            &json!({"_target":tab,"direction":"down","amount":"page"}),
        )
        .await?;
    assert_eq!(scrolled_down["accepted"], true);
    assert_eq!(scrolled_down["changed"], true);
    assert_eq!(scrolled_down["direction"], "down");
    let scrolled_up = browser
        .execute(
            ctx,
            "browser.page.scroll",
            &json!({"_target":tab,"direction":"up","amount":"page"}),
        )
        .await?;
    assert_eq!(scrolled_up["accepted"], true);
    assert_eq!(scrolled_up["changed"], true);

    let editor = semantic_query(browser, ctx, &tab, "textbox", "Editor").await?;
    let inspected = browser
        .execute(ctx, "browser.semantic.inspect", &json!({"_target":editor}))
        .await?;
    assert_eq!(inspected["semantic"]["role"], "textbox");
    assert!(
        inspected["semantic"]["actions"]
            .as_array()
            .is_some_and(|actions| { actions.iter().any(|action| action == "fill") })
    );
    browser
        .execute(ctx, "browser.element.focus", &json!({"_target":editor}))
        .await?;
    browser
        .execute(ctx, "browser.element.scroll", &json!({"_target":editor}))
        .await?;
    browser
        .execute(
            ctx,
            "browser.element.fill",
            &json!({"_target":editor,"text":"Edited semantically"}),
        )
        .await?;
    assert_eq!(
        browser.validate(&editor).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let waited = browser
        .execute(
            ctx,
            "browser.semantic.wait",
            &json!({
                "_target":tab,
                "role":"button",
                "name":"Loaded later",
                "exact_name":true,
                "present":true,
                "timeout_ms":5_000,
                "poll_ms":50
            }),
        )
        .await?;
    assert_eq!(waited["satisfied"], true);
    assert_eq!(waited["present"], true);

    let late = semantic_query(browser, ctx, &tab, "button", "Loaded later").await?;
    eprintln!("chromium-live step=hover-late");
    browser
        .execute(ctx, "browser.element.hover", &json!({"_target":late}))
        .await?;
    assert_eq!(
        browser.validate(&late).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let remember = semantic_query(browser, ctx, &tab, "checkbox", "Remember me").await?;
    eprintln!("chromium-live step=check-remember");
    let checked = browser
        .execute(
            ctx,
            "browser.element.check",
            &json!({"_target":remember,"checked":true}),
        )
        .await?;
    assert_eq!(checked["changed"], true);
    assert_eq!(checked["checked"], true);
    assert_eq!(
        browser.validate(&remember).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let country = semantic_query(browser, ctx, &tab, "combobox", "Country").await?;
    let selected = browser
        .execute(
            ctx,
            "browser.element.select",
            &json!({"_target":country,"label":"Canada"}),
        )
        .await?;
    assert_eq!(selected["selected"], "Canada");
    assert_eq!(
        browser.validate(&country).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let press_target = semantic_query(browser, ctx, &tab, "textbox", "Name").await?;
    let pressed = browser
        .execute(
            ctx,
            "browser.element.press",
            &json!({"_target":press_target,"key":"Tab","modifiers":[]}),
        )
        .await?;
    assert_eq!(pressed["key"], "Tab");
    assert_eq!(
        browser.validate(&press_target).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let drag_source = query(browser, ctx, &tab, "#drag-source").await?;
    let drag_target = query(browser, ctx, &tab, "#drag-target").await?;
    eprintln!("chromium-live step=drag-source-target");
    let dragged = browser
        .execute(
            ctx,
            "browser.element.drag_to",
            &json!({"_target":drag_source.clone(),"_target2":drag_target.clone()}),
        )
        .await?;
    assert_eq!(dragged["accepted"], true);
    assert_eq!(dragged["same_frame"], true);
    assert_eq!(
        browser.validate(&drag_source).await.unwrap_err().code,
        ErrorCode::StaleReference
    );
    assert_eq!(
        browser.validate(&drag_target).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let popup_link = semantic_query(browser, ctx, &tab, "link", "Open popup").await?;
    eprintln!("chromium-live step=popup-click");
    browser
        .execute(ctx, "browser.element.click", &json!({"_target":popup_link}))
        .await?;
    let popup = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let tabs = browser.execute(ctx, "browser.tab.list", &json!({})).await?;
            if let Some(row) = tabs["tabs"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["title"] == "Semwright Popup"))
            {
                return target(&row["ref"]);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await??;
    browser.validate(&popup).await?;
    browser
        .execute(ctx, "browser.tab.focus", &json!({"_target":popup.clone()}))
        .await?;
    browser
        .execute(ctx, "browser.tab.close", &json!({"_target":popup.clone()}))
        .await?;
    assert_eq!(
        browser.validate(&popup).await.unwrap_err().code,
        ErrorCode::StaleReference
    );
    browser.validate(&tab).await?;

    let dialog_button = semantic_query(browser, ctx, &tab, "button", "Open dialog").await?;
    eprintln!("chromium-live step=dialog-click");
    browser
        .execute(
            ctx,
            "browser.element.click",
            &json!({"_target":dialog_button}),
        )
        .await?;
    let dialog = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = browser
                .execute(ctx, "browser.dialog.status", &json!({"_target":tab}))
                .await?;
            if status["open"] == true {
                return Ok::<Value, semwright_types::Error>(status);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    assert_eq!(dialog["dialog_type"], "confirm");
    assert_eq!(dialog["message"], "Confirm semantic action");
    browser
        .execute(
            ctx,
            "browser.dialog.respond",
            &json!({"_target":tab,"accept":false}),
        )
        .await?;
    let closed = browser
        .execute(ctx, "browser.dialog.status", &json!({"_target":tab}))
        .await?;
    assert_eq!(closed["open"], false);

    let input = semantic_query(browser, ctx, &tab, "textbox", "Name").await?;
    browser
        .execute(
            ctx,
            "browser.element.fill",
            &json!({"_target":input,"text":"Semwright integration"}),
        )
        .await?;
    let snapshot = browser
        .execute(
            ctx,
            "browser.dom.snapshot",
            &json!({"_target":tab,"depth":4}),
        )
        .await?;
    assert_eq!(snapshot["sensitive_attributes_omitted"], true);
    let submit = semantic_query(browser, ctx, &tab, "button", "Submit").await?;
    eprintln!("chromium-live step=submit-click");
    browser
        .execute(ctx, "browser.element.click", &json!({"_target":submit}))
        .await?;
    let submitted = tokio::time::timeout(Duration::from_secs(10), async {
        while !requests
            .lock()
            .await
            .iter()
            .any(|r| r.contains("/done?name=Semwright+integration"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    if submitted.is_err() {
        // The fixture page keeps its latest input events in its title, so this tells a click
        // that never arrived from one that hit something else, and from a lost request.
        let tabs = browser.execute(ctx, "browser.tab.list", &json!({})).await;
        let requests = requests.lock().await;
        return Err(format!(
            "the form was not submitted as typed; requests: {requests:?}; tabs: {tabs:?}"
        )
        .into());
    }
    // The server has the request, but the browser may not show its answer yet.
    page_shown(browser, ctx, "Semwright submitted").await?;
    assert_eq!(
        browser.validate(&input).await.unwrap_err().code,
        ErrorCode::StaleReference
    );
    let back = browser
        .execute(ctx, "browser.page.back", &json!({"_target":tab}))
        .await?;
    assert_eq!(back["changed"], true);
    page_shown(browser, ctx, "Semwright fixture").await?;
    let _ = semantic_query(browser, ctx, &tab, "textbox", "Name").await?;
    let forward = browser
        .execute(ctx, "browser.page.forward", &json!({"_target":tab}))
        .await?;
    assert_eq!(forward["changed"], true);
    page_shown(browser, ctx, "Semwright submitted").await?;
    let _ = semantic_query(browser, ctx, &tab, "textbox", "Name").await?;
    browser
        .execute(
            ctx,
            "browser.page.reload",
            &json!({"_target":tab,"ignore_cache":true}),
        )
        .await?;
    let _ = semantic_query(browser, ctx, &tab, "textbox", "Name").await?;
    browser
        .execute(ctx, "browser.page.stop", &json!({"_target":tab}))
        .await?;
    let screenshot = browser
        .execute(ctx, "browser.screenshot", &json!({"_target":tab}))
        .await?;
    let encoded = serde_json::to_string(&screenshot)?;
    assert!(
        !encoded.contains("base64"),
        "Screenshots must use artifact handles"
    );
    println!("Rust CDP screenshot artifact metadata: {screenshot}");
    let screenshot_path = PathBuf::from(
        screenshot["artifact"]["path"]
            .as_str()
            .ok_or("Screenshot artifact path missing")?,
    );
    assert!(screenshot_path.is_file());
    let download = query(browser, ctx, &tab, "#download").await?;
    browser
        .execute(ctx, "browser.dom.click", &json!({"_target":download}))
        .await?;
    let downloads = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let value = browser
                .execute(ctx, "browser.downloads.status", &json!({}))
                .await?;
            if value["events"]
                .as_array()
                .is_some_and(|events| events.iter().any(|e| e.to_string().contains("canceled")))
            {
                return Ok::<Value, semwright_types::Error>(value);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await??;
    assert_eq!(downloads["enabled"], false);
    assert_eq!(downloads["automatic_download_size_limit"], true);
    assert!(downloads.get("download_directory").is_none());
    assert!(downloads["artifacts"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(
        browser
            .execute(
                ctx,
                "browser.tab.open",
                &json!({"url":"https://not-allowed.invalid/"})
            )
            .await
            .unwrap_err()
            .code,
        ErrorCode::PolicyDenied
    );
    browser
        .execute(ctx, "browser.tab.close", &json!({"_target":tab}))
        .await?;
    // Closing is an immediate lifecycle boundary, not a race with Target.getTargets.
    for _ in 0..16 {
        assert_eq!(
            browser.validate(&tab).await.unwrap_err().code,
            ErrorCode::StaleReference
        );
    }
    Ok(screenshot_path)
}
#[tokio::test]
#[ignore = "requires SEMWRIGHT_TEST_CHROMIUM pointing to a disposable Chromium-family executable"]
async fn real_chromium_native_input_navigation_download_denial_and_cleanup() -> TestResult {
    let executable = PathBuf::from(std::env::var("SEMWRIGHT_TEST_CHROMIUM")?);
    let sha256 = executable_sha256(&executable)?;
    let directory = tempfile::tempdir()?;
    let storage = directory.path().join("browser");
    let stop = CancellationToken::new();
    let guard = stop.clone().drop_guard();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let origin = fixture(stop.clone(), requests.clone()).await?;
    let browser = Chromium::new(
        BrowserConfig {
            executable,
            sha256,
            allowed_origins: vec![origin.clone()],
            allow_downloads: false,
            ..Default::default()
        },
        storage.clone(),
    )?;
    let ctx = Context {
        session: "real-browser-test".into(),
        request_id: semwright_types::unique_id(),
        cancellation: CancellationToken::new(),
    };
    let outcome = std::panic::AssertUnwindSafe(tokio::time::timeout(
        Duration::from_secs(90),
        exercise(&browser, &ctx, &origin, &requests),
    ))
    .catch_unwind()
    .await;
    browser.shutdown().await?;
    stop.cancel();
    drop(guard);
    assert!(
        !std::fs::read_dir(&storage)?
            .any(|entry| entry
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("profile-")))
    );
    let screenshot_path = match outcome {
        Ok(result) => result??,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    assert!(
        !screenshot_path.exists(),
        "browser-instance screenshot artifact must be removed on shutdown"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires SEMWRIGHT_TEST_CHROMIUM pointing to a disposable Chromium-family executable"]
async fn real_chromium_cross_origin_oopif_semantics_are_scoped() -> TestResult {
    let executable = PathBuf::from(std::env::var("SEMWRIGHT_TEST_CHROMIUM")?);
    let sha256 = executable_sha256(&executable)?;
    let directory = tempfile::tempdir()?;
    let storage = directory.path().join("browser");
    let stop = CancellationToken::new();
    let (parent_origin, child_origin) = cross_origin_frame_fixture(stop.clone()).await?;
    let browser = Chromium::new(
        BrowserConfig {
            executable,
            sha256,
            allowed_origins: vec![parent_origin.clone(), child_origin.clone()],
            allow_downloads: false,
            ..Default::default()
        },
        storage.clone(),
    )?;
    let ctx = Context {
        session: "oopif-browser-test".into(),
        request_id: semwright_types::unique_id(),
        cancellation: CancellationToken::new(),
    };
    browser
        .execute(&ctx, "browser.launch", &json!({"headless":true}))
        .await?;
    let opened = browser
        .execute(
            &ctx,
            "browser.tab.open",
            &json!({"url":format!("{parent_origin}/")}),
        )
        .await?;
    let tab = target(&opened["ref"])?;
    let parent_stable = query(&browser, &ctx, &tab, "#stable-parent").await?;
    let child_frame = frame_by_origin(&browser, &ctx, &tab, &child_origin).await?;
    let child_input =
        semantic_query(&browser, &ctx, &child_frame, "textbox", "Cross Name A").await?;
    browser
        .execute(
            &ctx,
            "browser.element.fill",
            &json!({"_target":child_input.clone(),"text":"OOPIF semantic input"}),
        )
        .await?;
    browser.validate(&child_input).await?;
    browser.validate(&parent_stable).await?;

    let before_navigation = browser
        .execute(
            &ctx,
            "browser.semantic.snapshot",
            &json!({"_target":child_frame,"depth":8,"max_nodes":64}),
        )
        .await?;
    assert!(
        before_navigation["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|row| row["name"] == "Cross Frame A"))
    );
    let next_link =
        semantic_query(&browser, &ctx, &child_frame, "link", "Next Cross Frame").await?;
    browser
        .execute(
            &ctx,
            "browser.element.focus",
            &json!({"_target":next_link.clone()}),
        )
        .await?;
    browser
        .execute(
            &ctx,
            "browser.element.press",
            &json!({"_target":next_link,"key":"Enter","modifiers":[]}),
        )
        .await?;

    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match browser.validate(&child_frame).await {
                Err(error) if error.code == ErrorCode::StaleReference => break,
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await?;
    browser.validate(&parent_stable).await?;

    let refreshed_frame = frame_by_origin(&browser, &ctx, &tab, &child_origin).await?;
    let refreshed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(value) = browser
                .execute(
                    &ctx,
                    "browser.semantic.snapshot",
                    &json!({"_target":refreshed_frame,"depth":8,"max_nodes":64}),
                )
                .await
                && value["nodes"]
                    .as_array()
                    .is_some_and(|nodes| nodes.iter().any(|row| row["name"] == "Cross Frame B"))
            {
                break Ok::<Value, semwright_types::Error>(value);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    assert_eq!(refreshed["source"], "cdp_accessibility_tree");
    browser.validate(&parent_stable).await?;

    browser.shutdown().await?;
    stop.cancel();
    assert!(
        !std::fs::read_dir(&storage)?
            .any(|entry| entry
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("profile-")))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires SEMWRIGHT_TEST_CHROMIUM pointing to a disposable Chromium-family executable"]
async fn real_chromium_upload_is_grant_scoped_and_privately_staged() -> TestResult {
    let executable = PathBuf::from(std::env::var("SEMWRIGHT_TEST_CHROMIUM")?);
    let sha256 = executable_sha256(&executable)?;
    let directory = tempfile::tempdir()?;
    let storage = directory.path().join("browser");
    let upload_root = tempfile::tempdir()?;
    let source = upload_root.path().join("payload.txt");
    let payload = b"Semwright bounded upload fixture";
    std::fs::write(&source, payload)?;
    let grant = FilesystemGrant {
        name: "uploads".into(),
        path: canonical_directory(upload_root.path())?,
        read: true,
        write: false,
    };
    let stop = CancellationToken::new();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let origin = fixture(stop.clone(), requests).await?;
    let browser = Chromium::new_with_grants(
        BrowserConfig {
            executable,
            sha256,
            allowed_origins: vec![origin.clone()],
            allow_downloads: false,
            ..Default::default()
        },
        storage.clone(),
        &[grant],
    )?;
    let ctx = Context {
        session: "upload-browser-test".into(),
        request_id: semwright_types::unique_id(),
        cancellation: CancellationToken::new(),
    };
    browser
        .execute(&ctx, "browser.launch", &json!({"headless":true}))
        .await?;
    let opened = browser
        .execute(
            &ctx,
            "browser.tab.open",
            &json!({"url":format!("{origin}/")}),
        )
        .await?;
    let tab = target(&opened["ref"])?;
    let upload = query(&browser, &ctx, &tab, "#upload").await?;

    let denied = browser
        .execute(
            &ctx,
            "browser.element.upload",
            &json!({"_target":upload.clone(),"root":"missing","paths":["payload.txt"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::PolicyDenied);
    browser.validate(&upload).await?;

    let traversal = browser
        .execute(
            &ctx,
            "browser.element.upload",
            &json!({"_target":upload.clone(),"root":"uploads","paths":["../payload.txt"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(traversal.code, ErrorCode::PolicyDenied);
    browser.validate(&upload).await?;

    let uploaded = browser
        .execute(
            &ctx,
            "browser.element.upload",
            &json!({"_target":upload.clone(),"root":"uploads","paths":["payload.txt"]}),
        )
        .await?;
    assert_eq!(uploaded["accepted"], true);
    assert_eq!(uploaded["files"], 1);
    assert_eq!(uploaded["bytes"], payload.len());
    assert_eq!(uploaded["source_root"], "uploads");
    assert_eq!(uploaded["host_source_paths_exposed_to_browser"], false);
    assert_eq!(uploaded["staging_lifetime"], "browser_instance");
    assert!(
        !serde_json::to_string(&uploaded)?.contains(upload_root.path().to_string_lossy().as_ref())
    );
    assert_eq!(std::fs::read(&source)?, payload);
    assert_eq!(
        browser.validate(&upload).await.unwrap_err().code,
        ErrorCode::StaleReference
    );

    let profile = std::fs::read_dir(&storage)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("profile-"))
        })
        .ok_or("browser profile missing")?;
    let staged = std::fs::read_dir(profile.join("uploads"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("payload.txt"))
        .find(|path| path.is_file())
        .ok_or("staged upload missing")?;
    assert_eq!(std::fs::read(staged)?, payload);

    browser.shutdown().await?;
    stop.cancel();
    assert!(
        !std::fs::read_dir(&storage)?
            .any(|entry| entry
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("profile-")))
    );
    Ok(())
}

#[cfg(unix)]
fn kill_owned_browser_processes(storage: &Path) -> TestResult<usize> {
    let marker = storage.to_string_lossy();
    let uid = std::fs::metadata("/proc/self")?.uid();
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let process_dir = entry.path();
        let Ok(metadata) = std::fs::metadata(&process_dir) else {
            continue;
        };
        if metadata.uid() != uid {
            continue;
        }
        let Ok(cmdline) = std::fs::read(process_dir.join("cmdline")) else {
            continue;
        };
        let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if text.contains(marker.as_ref()) {
            pids.push(pid);
        }
    }

    if pids.is_empty() {
        return Err("owned Chromium process was not found".into());
    }
    let mut killed_or_already_gone = 0usize;
    for pid in &pids {
        let process_dir = PathBuf::from(format!("/proc/{pid}"));
        let status = Command::new("/bin/kill")
            .arg("-KILL")
            .arg(pid.to_string())
            .status()?;
        if status.success() || !process_dir.exists() {
            killed_or_already_gone += 1;
            continue;
        }
        return Err(format!("failed to kill still-live owned Chromium process {pid}").into());
    }
    Ok(killed_or_already_gone)
}

/// Simulate a crash: force-kill every process whose command line names the owned profile.
#[cfg(windows)]
fn kill_owned_browser_processes(storage: &Path) -> TestResult<usize> {
    // The marker travels in the environment so no path quoting reaches PowerShell.
    let script = "$m = $env:SEMWRIGHT_KILL_MARKER; if (-not $m) { exit 2 }; \
        $p = @(Get-CimInstance -ClassName Win32_Process | \
        Where-Object { $_.CommandLine -and $_.CommandLine.Contains($m) }); \
        foreach ($x in $p) { Stop-Process -Id $x.ProcessId -Force -ErrorAction SilentlyContinue }; \
        Write-Output $p.Count";
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("SEMWRIGHT_KILL_MARKER", storage)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to enumerate owned Chromium processes: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let killed = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<usize>()?;
    if killed == 0 {
        return Err("owned Chromium process was not found".into());
    }
    Ok(killed)
}

async fn wait_until_not_running(browser: &Chromium, ctx: &Context) -> TestResult {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = browser.execute(ctx, "browser.status", &json!({})).await?;
            if status["running"] == false {
                return Ok::<(), semwright_types::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    Ok(())
}

async fn stable_main_document_ref(
    browser: &Chromium,
    ctx: &Context,
    tab: &NativeTarget,
) -> TestResult<NativeTarget> {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let candidate = query(browser, ctx, tab, "#stable").await?;
            tokio::time::sleep(Duration::from_millis(100)).await;
            if browser.validate(&candidate).await.is_ok() {
                return Ok::<NativeTarget, Box<dyn std::error::Error + Send + Sync>>(candidate);
            }
        }
    })
    .await?
}

/// The child frame once its semantic tree holds `text`. A navigation commits, and makes older
/// references stale, before the new document is parsed, so one snapshot can come too early.
async fn child_frame_showing(
    browser: &Chromium,
    ctx: &Context,
    tab: &NativeTarget,
    text: &str,
) -> TestResult<NativeTarget> {
    let mut last = String::from("no child frame was listed");
    let found = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match child_frame_snapshot(browser, ctx, tab).await {
                Ok(Some((frame, nodes))) => {
                    if nodes
                        .as_array()
                        .is_some_and(|nodes| nodes.iter().any(|row| row["name"] == text))
                    {
                        return frame;
                    }
                    last = nodes.to_string();
                }
                Ok(None) => {}
                Err(error) => last = error.to_string(),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    found.map_err(|_| format!("child frame never showed {text:?}; last seen: {last}").into())
}

async fn child_frame_snapshot(
    browser: &Chromium,
    ctx: &Context,
    tab: &NativeTarget,
) -> TestResult<Option<(NativeTarget, Value)>> {
    let list = browser
        .execute(ctx, "browser.frame.list", &json!({"_target":tab}))
        .await?;
    let Some(child) = list["frames"].as_array().and_then(|rows| {
        rows.iter()
            .find(|row| !row["parent_frame_id"].is_null() && row["allowed_origin"] == true)
    }) else {
        return Ok(None);
    };
    let frame = target(&child["ref"])?;
    let mut snapshot = browser
        .execute(
            ctx,
            "browser.semantic.snapshot",
            &json!({"_target":frame,"depth":8,"max_nodes":64}),
        )
        .await?;
    Ok(Some((frame, snapshot["nodes"].take())))
}

#[tokio::test]
#[ignore = "requires SEMWRIGHT_TEST_CHROMIUM pointing to a disposable Chromium-family executable"]
async fn real_chromium_quota_multiframe_crash_recovery_and_artifact_lifecycle() -> TestResult {
    let executable = PathBuf::from(std::env::var("SEMWRIGHT_TEST_CHROMIUM")?);
    let sha256 = executable_sha256(&executable)?;
    let directory = tempfile::tempdir()?;
    let storage = directory.path().join("browser");
    let stop = CancellationToken::new();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let origin = fixture(stop.clone(), requests).await?;
    let browser = Chromium::new(
        BrowserConfig {
            executable,
            sha256,
            allowed_origins: vec![origin.clone()],
            allow_downloads: true,
            max_download_bytes: 4 * 1024,
            max_total_download_bytes: 8 * 1024,
            max_downloads: 2,
        },
        storage.clone(),
    )?;
    let ctx = Context {
        session: "hardening-browser-test".into(),
        request_id: semwright_types::unique_id(),
        cancellation: CancellationToken::new(),
    };
    browser
        .execute(&ctx, "browser.launch", &json!({"headless":true}))
        .await?;

    let frames = browser
        .execute(
            &ctx,
            "browser.tab.open",
            &json!({"url":format!("{origin}/frames")}),
        )
        .await?;

    let frames_tab = target(&frames["ref"])?;
    let child_frame = child_frame_showing(&browser, &ctx, &frames_tab, "Frame A").await?;
    let stable = stable_main_document_ref(&browser, &ctx, &frames_tab).await?;
    let next_frame = semantic_query(&browser, &ctx, &child_frame, "link", "Next Frame").await?;
    browser
        .execute(
            &ctx,
            "browser.element.focus",
            &json!({"_target":next_frame.clone()}),
        )
        .await?;
    browser
        .execute(
            &ctx,
            "browser.element.press",
            &json!({"_target":next_frame,"key":"Enter","modifiers":[]}),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match browser.validate(&child_frame).await {
                Err(error) if error.code == ErrorCode::StaleReference => break,
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await?;
    browser.validate(&stable).await?;
    let refreshed = query(&browser, &ctx, &frames_tab, "#stable").await?;
    browser.validate(&refreshed).await?;
    child_frame_showing(&browser, &ctx, &frames_tab, "Frame B").await?;

    let page = browser
        .execute(
            &ctx,
            "browser.tab.open",
            &json!({"url":format!("{origin}/")}),
        )
        .await?;
    let page_tab = target(&page["ref"])?;
    let screenshot = browser
        .execute(&ctx, "browser.screenshot", &json!({"_target":page_tab}))
        .await?;
    let screenshot_path = PathBuf::from(
        screenshot["artifact"]["path"]
            .as_str()
            .ok_or("screenshot artifact path missing")?,
    );
    assert!(screenshot_path.is_file());

    let large = query(&browser, &ctx, &page_tab, "#large-download").await?;
    browser
        .execute(&ctx, "browser.dom.click", &json!({"_target":large}))
        .await?;
    let quota = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let status = browser
                .execute(&ctx, "browser.downloads.status", &json!({}))
                .await?;
            if status["quota_cancellations"].as_u64().unwrap_or(0) > 0 {
                return Ok::<Value, semwright_types::Error>(status);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await??;
    assert_eq!(quota["automatic_download_size_limit"], true);
    assert!(quota["artifacts"].as_array().is_some_and(Vec::is_empty));
    assert!(
        quota["events"]
            .as_array()
            .is_some_and(|events| { events.iter().any(|event| event["quota_exceeded"] == true) })
    );

    assert!(kill_owned_browser_processes(&storage)? > 0);
    wait_until_not_running(&browser, &ctx).await?;
    browser
        .execute(&ctx, "browser.launch", &json!({"headless":true}))
        .await?;
    assert_eq!(
        browser.validate(&page_tab).await.unwrap_err().code,
        ErrorCode::StaleReference
    );
    assert!(
        !screenshot_path.exists(),
        "crash recovery must remove browser-instance screenshot artifacts"
    );

    browser.shutdown().await?;
    stop.cancel();
    assert!(
        !std::fs::read_dir(&storage)?
            .any(|entry| entry
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("profile-")))
    );
    Ok(())
}
