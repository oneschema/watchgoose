// SPDX-License-Identifier: MPL-2.0

use super::{
    Command, PathArgument, check_count, parse_freshness, queries::query_object, run,
    states::parse_state_name, sync_failed,
};
use crate::{
    clock::ClockSpec,
    error::CommandError,
    names::SubscriptionName,
    query::Query,
    registry::IfNotWatched,
    root::Root,
    session::{
        Reply, Session, response,
        subscription::{FlushOutcome, NewSubscription, Policy, StatePolicy},
    },
    value::{Object, Value, object},
};
use std::collections::BTreeSet;

pub(super) const COMMANDS: &[Command] = &[
    Command::anyone("subscribe", PathArgument::Required, run!(subscribe)),
    Command::anyone("unsubscribe", PathArgument::Required, run!(unsubscribe)),
    Command::anyone(
        "flush-subscriptions",
        PathArgument::Required,
        run!(flush_subscriptions),
    ),
];

async fn subscribe(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    if args.len() != 4 {
        return Err(CommandError::failed("wrong number of arguments for subscribe"));
    }
    let root = session.root_in_time(args, IfNotWatched::Fail, args.get(3)).await?;
    let name = args[2].as_str().ok_or_else(|| {
        CommandError::failed("expected 2nd parameter to be subscription name")
    })?;
    let spec = query_object(&args[3])?;
    let query = Query::parse(spec, root.case())?.without_generators();
    if let Some(ClockSpec::Timestamp(_)) = query.since {
        return Err(CommandError::failed(
            "subscribe does not support a unix timestamp since; use a clock",
        ));
    }
    let mut policies = Vec::new();
    for (key, policy) in [("defer", Policy::Defer), ("drop", Policy::Drop)] {
        let Some(states) = spec.get(key) else { continue };
        let states = states.as_str_list().ok_or_else(|| {
            CommandError::failed(format!("{key} field must be an array of strings"))
        })?;
        for state in states {
            policies.push(StatePolicy { state: parse_state_name(state)?, policy });
        }
    }
    let flag = |name: &str, default| match spec.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_bool()
            .ok_or_else(|| CommandError::failed(format!("{name} must be boolean"))),
    };
    let new = NewSubscription {
        query,
        policies,
        defer_vcs: flag("defer_vcs", true)?,
        directory_changes: flag("watchy_directory_changes", false)?,
        spec: args[3].clone(),
    };
    let messages = session.subscribe(&root, SubscriptionName::new(name), new).await?;
    Ok(Reply::Messages(messages))
}

async fn unsubscribe(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    session.root(args, IfNotWatched::Fail).await?;
    let name = args.get(2).and_then(Value::as_str).ok_or_else(|| {
        CommandError::failed("expected 2nd parameter to be subscription name")
    })?;
    let deleted = session.unsubscribe(&SubscriptionName::new(name));
    Ok(response([("unsubscribe", Value::text(name)), ("deleted", Value::Bool(deleted))])
        .into())
}

async fn flush_subscriptions(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    check_count(args, 3)?;
    let options = args[2].as_object().ok_or_else(|| {
        CommandError::failed("the options for 'flush-subscriptions' must be an object")
    })?;
    let timeout = options.get("sync_timeout").ok_or_else(|| {
        CommandError::failed("key 'sync_timeout' is not present in this json object")
    })?;
    let freshness = parse_freshness(timeout)
        .ok_or_else(|| CommandError::failed("'sync_timeout' must be an integer"))?;
    let root = session.root_in_time(args, IfNotWatched::Fail, args.get(2)).await?;
    let names = names_to_flush(session, options, &root)?;
    let sync = root.sync(freshness, session.caller.asked).await.map_err(sync_failed)?;
    let mut answer = response([]);
    root.add_warning(&sync.snapshot, &mut answer);

    let mut outcomes = Vec::new();
    for name in names {
        // <llm-prose>
        // Once the watch has ended, the outcome is replaced below anyway, and searching
        // the lost root could get stuck.
        // </llm-prose>
        let outcome = match root.end_reason() {
            Some(_) => FlushOutcome::NothingToSend,
            None => session.flush(&name, sync.clone()).await?,
        };
        outcomes.push((name, outcome));
    }
    // <llm-prose>
    // The watch can end while a later subscription waits for Git. If so, we replace
    // earlier messages so the client hears only that the watch ended.
    // </llm-prose>
    let ended = root.end_reason();
    let mut messages = Vec::new();
    let mut synced = Vec::new();
    let mut no_sync_needed = Vec::new();
    let mut dropped = Vec::new();
    for (name, outcome) in outcomes {
        let cancelled = ended.as_ref().and_then(|reason| session.cancel(&name, reason));
        let list = match cancelled.map_or(outcome, FlushOutcome::Failed) {
            FlushOutcome::Synced(message) => {
                messages.push(message);
                &mut synced
            }
            FlushOutcome::NothingToSend => &mut no_sync_needed,
            FlushOutcome::Dropped { earlier } => {
                messages.extend(earlier);
                &mut dropped
            }
            // <llm-prose>
            // Returning an error would drop the other subscriptions' messages, whose
            // changes already count as sent.
            // </llm-prose>
            FlushOutcome::Failed(message) => {
                messages.push(message);
                continue;
            }
        };
        list.push(Value::text(name.to_string()));
    }
    answer.extend(object([
        ("synced", Value::Array(synced)),
        ("no_sync_needed", Value::Array(no_sync_needed)),
        ("dropped", Value::Array(dropped)),
    ]));
    // <llm-prose>
    // The answer goes last so that by the time a client reads it, it has received every
    // change the flushes found.
    // </llm-prose>
    messages.push(answer);
    Ok(Reply::Messages(messages))
}

// <llm-prose>
/// A flush can end a subscription, so we return a set to avoid flushing a duplicate name
/// twice and failing the whole command.
// </llm-prose>
fn names_to_flush(
    session: &Session,
    options: &Object,
    root: &Root,
) -> Result<BTreeSet<SubscriptionName>, CommandError> {
    let Some(names) = options.get("subscriptions") else {
        return Ok(session.subscriptions_on(root));
    };
    let names = names.as_str_list().ok_or_else(|| {
        CommandError::failed(
            "expected 'subscriptions' to be an array of subscription names",
        )
    })?;
    let names: BTreeSet<_> = names.into_iter().map(SubscriptionName::new).collect();
    for name in &names {
        session.check_subscribed_on(name, root)?;
    }
    Ok(names)
}
