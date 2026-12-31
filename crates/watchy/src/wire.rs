// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Converts between the library's types and protocol messages for the daemon and client.
//! This module is hidden from the docs because it isn't a public API.
// </llm-prose>

use crate::clock::{Clock, WatchId};
use thiserror::Error;
use watchy_core::store::Tick;
use watchy_types::{query, request::WatchId as WatchIdMessage, units::Unsigned};

pub trait Wire: Sized {
    type Message;

    fn to_message(self) -> Self::Message;
    fn from_message(message: Self::Message) -> Result<Self, BadMessage>;
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct BadMessage(pub String);

macro_rules! same_fields {
    ($($type:ty => $message:path { $($field:ident),* $(,)? })*) => {$(
        impl Wire for $type {
            type Message = $message;

            fn to_message(self) -> Self::Message {
                let Self { $($field),* } = self;
                $message { $($field: $field.to_message()),* }
            }

            fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
                let $message { $($field),* } = message;
                Ok(Self { $($field: Wire::from_message($field)?),* })
            }
        }
    )*};
}

macro_rules! newtypes {
    ($($type:ident($inner:ty)),*) => {$(
        impl Wire for $type {
            type Message = <$inner as Wire>::Message;

            fn to_message(self) -> Self::Message {
                self.0.to_message()
            }

            fn from_message(message: Self::Message) -> Result<Self, BadMessage> {
                <$inner>::from_message(message).map(Self)
            }
        }
    )*};
}

impl Wire for u64 {
    type Message = Unsigned;

    fn to_message(self) -> Unsigned {
        self.into()
    }

    fn from_message(message: Unsigned) -> Result<Self, BadMessage> {
        Ok(message.into())
    }
}

newtypes!(Tick(u64));

same_fields! {
    Clock => query::Clock { watch, tick }
}

impl Wire for WatchId {
    type Message = WatchIdMessage;

    fn to_message(self) -> WatchIdMessage {
        WatchIdMessage(self.0.into())
    }

    fn from_message(message: WatchIdMessage) -> Result<Self, BadMessage> {
        Ok(Self(message.0.into()))
    }
}
