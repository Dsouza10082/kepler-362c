use super::*;

#[tokio::test]
async fn review_cut_complete_payload() -> Result<()> {
    let (_data, _fake, agent, folder) = scripted(vec![
        Say::CutCall("write", r#"{"path":"sample.txt","content":"new"}"#),
        text("Finished."),
    ])
    .await?;
    std::fs::write(folder.join("sample.txt"), "initial")?;
    let _ = ask(&agent, "Check the sample").await?;
    let changed = std::fs::read_to_string(folder.join("sample.txt"))? != "initial";
    agent.close().await?;
    assert!(!changed, "Change applied despite finish_reason=length");
    Ok(())
}

#[tokio::test]
async fn review_private_diff() -> Result<()> {
    let (_data, _fake, agent, folder) = scripted(vec![
        Say::Calls(vec![(
            "write",
            json!({"path":"sample.txt","content":"new"}),
        )]),
        text("Finished."),
    ])
    .await?;
    let sentinel = "syntheticMarkerExample882";
    let content = format!("API_KEY={sentinel}\n");
    assert!(!crate::shell::redact(&content).contains(sentinel));
    std::fs::write(folder.join("sample.txt"), content)?;
    let _ = ask(&agent, "Replace the test file").await?;
    let in_chat = agent
        .history()
        .await?
        .iter()
        .any(|entry| entry.content.contains(sentinel));
    let checkpoint = std::fs::read_to_string(agent.provider.data.join("work.json"))?;
    agent.close().await?;
    assert!(
        !in_chat && !checkpoint.contains(sentinel),
        "Found synthetic credential in history={in_chat}, checkpoint={}",
        checkpoint.contains(sentinel)
    );
    Ok(())
}

#[tokio::test]
async fn review_command_history() -> Result<()> {
    let (_data, fake, agent, _folder) = scripted(vec![
        run(either(
            "API_KEY=syntheticMarkerExample882 true",
            "$env:API_KEY='syntheticMarkerExample882'",
        )),
        text("Finished."),
        text("Second response."),
    ])
    .await?;
    let _ = ask(&agent, "Try the sample").await?;
    let _ = ask(&agent, "Which topic next?").await?;
    let asked = fake.asked();
    agent.close().await?;
    assert_eq!(asked.len(), 3);
    assert!(
        asked
            .iter()
            .all(|request| !request.to_string().contains("syntheticMarkerExample882")),
        "Synthetic value present in subsequent request"
    );
    Ok(())
}

#[tokio::test]
async fn review_stop_between_two_writes() -> Result<()> {
    let (_data, _fake, agent, folder) = scripted(vec![
        Say::Calls(vec![
            ("write", json!({"path":"first.txt","content":"a"})),
            ("write", json!({"path":"second.txt","content":"b"})),
        ]),
        text("Finished."),
    ])
    .await?;
    let control = &agent.provider.control;
    let emit = |part: String| {
        if part.contains("kepler:result") {
            control.stop.request();
        }
    };
    let mut work = Work {
        service: &agent.provider.service,
        memory: &agent.provider.memory,
        control,
        session: agent.session,
        turn: xt_domain::ids::TurnId::generate(&SystemIds),
        request: "Create sample text files",
        file: None,
        effort: Effort::Off,
        data: &agent.provider.data,
        emit: &emit,
        log: String::new(),
        allowed: vec![],
    };
    work.finish("Use sample data.", vec![], &["write"]).await?;
    assert!(control.stop.requested() && folder.join("first.txt").exists());
    let second = folder.join("second.txt").exists();
    agent.close().await?;
    assert!(!second, "Second file was written after stop");
    Ok(())
}

#[tokio::test]
async fn failed_checkpoint_prevents_file_change() -> Result<()> {
    let (_data, _fake, agent, folder) = scripted(vec![Say::Calls(vec![(
        "write",
        json!({"path":"sample.txt","content":"unexpected"}),
    )])])
    .await?;
    std::fs::create_dir(agent.provider.data.join("work.json"))?;
    let error = ask(&agent, "Check the sample").await.unwrap_err();
    assert!(error.to_string().contains("recovery record"), "{error}");
    assert!(!folder.join("sample.txt").exists());
    agent.close().await
}

#[tokio::test]
async fn recognized_secrets_do_not_enter_the_journal_or_model_prompt() -> Result<()> {
    let (_data, fake, agent, _) = scripted(vec![text("OK")]).await?;
    let marker = "syntheticMarkerExample882";
    ask(&agent, &format!("Explain this line\nAPI_KEY={marker}")).await?;
    let journal = agent.provider.memory.journal(agent.session).await?;
    let sent = fake.asked().first().unwrap().to_string();
    assert!(sent.contains("[redacted]") && !sent.contains(marker));
    assert!(!format!("{journal:?}").contains(marker));
    agent.close().await
}
