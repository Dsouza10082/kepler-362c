use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;
use url::Url;

fn endpoint(link: &str) -> Result<Url> {
    let url = Url::parse(link).context(
        "Type a folder path such as /learn ~/Code/demo, or a public https://github.com URL.",
    )?;
    ensure!(
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && !link.contains(['\\', '%'])
            && !link.contains("/../"),
        "Use a public https://github.com URL."
    );
    let parts: Vec<_> = url.path().trim_matches('/').split('/').collect();
    ensure!(
        parts.iter().all(|p| !p.is_empty()
            && p.len() <= 128
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))),
        "Unsupported GitHub path."
    );
    let api = match parts.as_slice() {
        [owner, repo] => format!("https://api.github.com/repos/{owner}/{repo}/readme"),
        [owner, repo, "blob", branch, file @ ..]
            if file
                .last()
                .is_some_and(|s| s.to_ascii_lowercase().ends_with(".md")) =>
        {
            format!(
                "https://api.github.com/repos/{owner}/{repo}/contents/{}?ref={branch}",
                file.join("/")
            )
        }
        _ => bail!("Use a repository URL or a GitHub Markdown file link."),
    };
    Ok(Url::parse(&api)?)
}

pub async fn fetch(link: &str) -> Result<String> {
    let mut res = crate::inference::client()?
        .get(endpoint(link)?)
        .header("Accept", "application/vnd.github.raw+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await?;
    ensure!(
        res.status() == 200,
        "GitHub returned HTTP {}. Check the public URL or try again later.",
        res.status().as_u16()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 128 * 1024,
            "Choose a Markdown document smaller than 128 KiB."
        );
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(bytes)?;
    ensure!(
        !text.trim().is_empty() && !text.contains('\0'),
        "Expected a text document."
    );
    Ok(text)
}

#[test]
fn allowed_paths() {
    assert_eq!(
        endpoint("https://github.com/org/repo").unwrap().path(),
        "/repos/org/repo/readme"
    );
    assert_eq!(
        endpoint("https://github.com/org/repo/blob/main/docs/SECURITY.md")
            .unwrap()
            .as_str(),
        "https://api.github.com/repos/org/repo/contents/docs/SECURITY.md?ref=main"
    );
    assert!(
        endpoint("demo")
            .unwrap_err()
            .to_string()
            .contains("folder path")
    );
    for url in [
        "http://github.com/a/b",
        "https://github.com.evil/a/b",
        "https://x@github.com/a/b",
        "https://github.com/a/b/blob/main/a.rs",
        "https://github.com/a/b?x=3",
        "https://github.com/a/b/blob/main/%2e%2e/x.md",
    ] {
        assert!(endpoint(url).is_err());
    }
}
