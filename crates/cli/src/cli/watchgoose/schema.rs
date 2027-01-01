// SPDX-License-Identifier: MPL-2.0

use super::output::Failure;
use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};
use watchgoose_types::version::ProtocolVersion;

const JSON_OUTPUT: &str = include_str!("../../../schemas/json-format-1.json");

#[derive(Debug, clap::Subcommand)]
pub enum SelfCommand {
    /// Print a JSON Schema that is built into watchgoose
    Schema {
        #[command(subcommand)]
        kind: SchemaKind,
    },
}

#[derive(Debug, clap::Subcommand)]
pub enum SchemaKind {
    /// Print the JSON Schema for the output of `watchgoose --json`
    JsonOutput(SchemaOptions),

    /// Print the JSON Schema for the protocol between programs and the daemon
    Protocol(SchemaOptions),
}

#[derive(Debug, clap::Args)]
pub struct SchemaOptions {
    /// Write to this file instead of standard output
    #[arg(short, long, value_name = "PATH")]
    output: Option<PathBuf>,
}

impl SelfCommand {
    pub fn run(&self) -> Result<(), Failure> {
        let Self::Schema { kind } = self;
        match kind {
            SchemaKind::JsonOutput(options) => options.write(JSON_OUTPUT),
            SchemaKind::Protocol(options) => {
                options.write(ProtocolVersion::LATEST_SCHEMA)
            }
        }
    }
}

impl SchemaOptions {
    fn write(&self, schema: &str) -> Result<(), Failure> {
        let (written, place) = match &self.output {
            Some(path) => (fs::write(path, schema), path.display().to_string()),
            None => {
                let mut stdout = io::stdout().lock();
                let written = stdout.write_all(schema.as_bytes());
                (written.and_then(|()| stdout.flush()), "standard output".to_owned())
            }
        };
        written.map_err(|error| {
            Failure::Failed(format!("can't write the schema to {place}: {error}"))
        })
    }
}
