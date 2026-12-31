// SPDX-License-Identifier: MPL-2.0

use std::io;
use tokio::{
    select,
    signal::windows::{
        CtrlBreak, CtrlC, CtrlClose, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close,
        ctrl_shutdown,
    },
};

pub fn prepare_signals() -> io::Result<()> {
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    Interrupt,
    Break,
    Close,
    Shutdown,
}

#[derive(Debug)]
pub struct StopSignals {
    interrupt: CtrlC,
    interrupt_break: CtrlBreak,
    close: CtrlClose,
    shutdown: CtrlShutdown,
}

impl StopSignals {
    pub fn register() -> io::Result<Self> {
        Ok(Self {
            interrupt: ctrl_c()?,
            interrupt_break: ctrl_break()?,
            close: ctrl_close()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    pub async fn receive(&mut self) -> StopSignal {
        select! {
            _ = self.interrupt.recv() => StopSignal::Interrupt,
            _ = self.interrupt_break.recv() => StopSignal::Break,
            _ = self.close.recv() => StopSignal::Close,
            _ = self.shutdown.recv() => StopSignal::Shutdown,
        }
    }
}
