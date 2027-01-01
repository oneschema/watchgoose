// SPDX-License-Identifier: MPL-2.0

use super::{
    Command,
    command::{PathArgument, run},
};
use crate::{
    error::CommandError,
    names::TriggerName,
    query::legacy_args::{LegacyArgs, check_legacy_args},
    registry::{Disposition, IfNotWatched},
    session::{Reply, Session, response},
    trigger::{TriggerDefinition, TriggerSpec},
    value::Value,
};

pub(super) const COMMANDS: &[Command] = &[
    Command::owner("trigger", PathArgument::Required, run!(trigger)),
    Command::owner("trigger-del", PathArgument::Required, run!(trigger_del)),
    Command::owner("trigger-list", PathArgument::Required, run!(trigger_list)),
];

async fn trigger(session: &mut Session, args: &[Value]) -> Result<Reply, CommandError> {
    let root = session.root(args, IfNotWatched::Fail).await?;
    let Some(definition) = args.get(2) else {
        return Err(CommandError::failed("not enough arguments"));
    };
    let definition = if definition.as_string().is_some() {
        check_legacy_args(args, 3)?;
        TriggerDefinition::from_patterns(definition, LegacyArgs::parse(&args[3..]))?
    } else {
        TriggerDefinition::from_request(definition.clone())?
    };
    let spec = TriggerSpec::parse(definition, &root)?;
    let name = spec.name().clone();
    let disposition = match session.host.registry.set_trigger(&root, spec).await? {
        Disposition::AlreadyDefined => "already_defined",
        Disposition::Created => "created",
        Disposition::Replaced => "replaced",
    };
    let mut answer = response([
        ("triggerid", Value::text(name.to_string())),
        ("disposition", Value::text(disposition)),
    ]);
    session.host.registry.add_save_warning(&mut answer);
    Ok(answer.into())
}

async fn trigger_del(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let root = session.root(args, IfNotWatched::Fail).await?;
    if args.len() != 3 {
        return Err(CommandError::failed("wrong number of arguments"));
    }
    let name = args[2].as_str().ok_or_else(|| {
        CommandError::failed("expected 2nd parameter to be trigger name")
    })?;
    let name = TriggerName::new(name).map_err(CommandError::failed)?;
    let deleted = session.host.registry.remove_trigger(&root, &name).await?;
    let mut answer =
        response([("deleted", Value::Bool(deleted)), ("trigger", args[2].clone())]);
    session.host.registry.add_save_warning(&mut answer);
    Ok(answer.into())
}

async fn trigger_list(
    session: &mut Session,
    args: &[Value],
) -> Result<Reply, CommandError> {
    let root = session.root(args, IfNotWatched::Fail).await?;
    let definitions = session.host.registry.trigger_definitions(&root).await?;
    let triggers = definitions.into_iter().map(Value::from).collect();
    Ok(response([("triggers", Value::Array(triggers))]).into())
}
