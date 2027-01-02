use super::*;

async fn revoke_during_reminder_page(unpair: bool) {
    let (service, _, notifier) = crate::tests::make_service(false);
    let f = Fixture(Arc::new(Host {
        service: service.clone(),
        reminder_creates: Mutex::new(()),
    }));
    let connect = |proof| {
        let mut req = hello("test", 23, IPC_PROTOCOL_VERSION);
        let IpcParams::Hello(params) = &mut req.params else {
            unreachable!()
        };
        params.credential = Some(dotools_protocol::SessionCredential([proof; 32]));
        req
    };
    let IpcResult::Hello(owner) = exchange(&mut f.connect(), connect(1)).await.unwrap() else {
        panic!()
    };
    let IpcResult::Hello(proxy) = exchange(&mut f.connect(), connect(2)).await.unwrap() else {
        panic!()
    };
    let owner = owner.assigned_client_id;
    let proxy = proxy.assigned_client_id;
    service.set_mcp_pairing_ui(&proxy, &owner, true).unwrap();
    service
        .update_client_grant_field_ui(&owner, crate::ClientGrantField::RemindersBodyRead, true)
        .unwrap();
    for client in ["other", &owner] {
        f.command(
            client,
            IpcCommand::CreateReminder {
                title: format!("title-{client}"),
                body: Some("private".into()),
                on_click_url: None,
                schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
            },
        )
        .await
        .unwrap();
    }
    let mut io = f.connect();
    let IpcResult::Hello(linked) = exchange(&mut io, connect(2)).await.unwrap() else {
        panic!()
    };
    assert_eq!(linked.assigned_client_id, owner);
    let page = || {
        JsonRpcRequest::command(
            meta(),
            IpcCommand::ListReminders {
                limit: Some(1),
                offset: 0,
                include_inactive: false,
            },
        )
    };
    let IpcResult::Payload(full) = exchange(&mut io, page()).await.unwrap() else {
        panic!()
    };
    assert!(matches!(
        *full,
        IpcPayload::Reminders {
            next_offset: Some(1),
            ..
        }
    ));
    // The notifier runs after the records were loaded, before pagination.
    *notifier.on_permission_check.lock().unwrap() = Some(Box::new(move || {
        if unpair {
            service.set_mcp_pairing_ui(&proxy, &owner, false).unwrap();
        } else {
            service
                .update_client_grant_field_ui(
                    &owner,
                    crate::ClientGrantField::RemindersBodyRead,
                    false,
                )
                .unwrap();
        }
    }));
    assert_eq!(
        exchange(&mut io, page()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    if !unpair {
        let IpcResult::Payload(fresh) = exchange(&mut io, page()).await.unwrap() else {
            panic!()
        };
        let IpcPayload::Reminders {
            reminders,
            next_offset,
            ..
        } = *fresh
        else {
            panic!()
        };
        assert_eq!(next_offset, None);
        assert_eq!(reminders.len(), 1);
        assert_eq!(
            reminders[0].created_by_client.as_deref(),
            Some(linked.assigned_client_id.as_str())
        );
        assert!(reminders[0].body.is_none());
    }
}

#[tokio::test]
async fn queued_reminder_create_loses_authority_before_writing() {
    let f = Fixture::new();
    let service = &f.0.service;
    let session = Session {
        id: "mcp-session".into(),
        client: "mcp-owner".into(),
    };
    for id in [&session.id, &session.client] {
        service.storage.record_mcp_connection(id, "test").unwrap();
    }
    service
        .set_mcp_pairing_ui(&session.id, &session.client, true)
        .unwrap();
    session.check_pairing(service).unwrap();
    let guard = f.0.reminder_creates.lock().await;
    let create = f.0.clone().dispatch(
        session.clone(),
        RequestMeta {
            idempotency_key: Some("queued".into()),
            ..meta()
        },
        IpcCommand::CreateReminder {
            title: "queued".into(),
            body: None,
            on_click_url: None,
            schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
        },
        slot(),
    );
    tokio::pin!(create);
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(create.as_mut().poll(cx))).await;
    assert!(first.is_pending());
    service
        .set_mcp_pairing_ui(&session.id, &session.client, false)
        .unwrap();
    drop(guard);
    assert_eq!(create.await.unwrap_err().code, ErrorCode::PermissionDenied);
    assert!(service.storage.list_reminders(true).unwrap().is_empty());
}

#[tokio::test]
async fn unpairing_after_dispatch_does_not_claim_a_write_was_prevented() {
    let (service, _, notifier) = crate::tests::make_service(false);
    let f = Fixture(Arc::new(Host {
        service: service.clone(),
        reminder_creates: Mutex::new(()),
    }));
    let session = Session {
        id: "mcp-session".into(),
        client: "mcp-owner".into(),
    };
    for id in [&session.id, &session.client] {
        service.storage.record_mcp_connection(id, "test").unwrap();
    }
    service
        .set_mcp_pairing_ui(&session.id, &session.client, true)
        .unwrap();
    let storage = service.storage.clone();
    *notifier.on_permission_check.lock().unwrap() = Some(Box::new(move || {
        storage
            .set_mcp_pairing("mcp-session", "mcp-owner", false)
            .unwrap();
    }));
    let error =
        f.0.clone()
            .dispatch(
                session,
                meta(),
                IpcCommand::CreateReminder {
                    title: "private".into(),
                    body: None,
                    on_click_url: None,
                    schedule: ScheduleSpec::RelativeSeconds { delay_seconds: 60 },
                },
                slot(),
            )
            .await
            .unwrap_err();
    assert_eq!(service.storage.list_reminders(true).unwrap().len(), 1);
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert!(!error.message.contains("private"));
}

#[tokio::test]
async fn in_flight_page_rejects_unpaired_session() {
    revoke_during_reminder_page(true).await;
}

#[tokio::test]
async fn in_flight_page_rejects_revoked_cross_client_visibility() {
    revoke_during_reminder_page(false).await;
}
