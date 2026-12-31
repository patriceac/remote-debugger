//! Independent, temporary recovery worker for a guarded local upgrade.
//! Registered before the pending marker is published and removed on commit
//! or rollback. The task never accepts a caller-selected command or argument.
use super::{INVALID, Paths, need, same};
use crate::explorer::Apartment;
use std::{io, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use windows::{
    Win32::{
        Foundation::{VARIANT_FALSE, VARIANT_TRUE},
        System::{Com::*, TaskScheduler::*, Variant::VARIANT},
    },
    core::{BSTR, Interface},
};

const NAME: &str = "RemoteDebugger-UpdateRecovery";
const ARGUMENT: &str = "--recover-update";

pub(super) fn worker(p: &Paths) -> std::path::PathBuf {
    p.support.join("RemoteDebugger.Recovery.exe")
}

fn scheduler() -> windows::core::Result<(ITaskService, ITaskFolder)> {
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty)?;
        let folder = service.GetFolder(&BSTR::from("\\"))?;
        Ok((service, folder))
    }
}

fn verify(p: &Paths, task: &IRegisteredTask) -> io::Result<()> {
    unsafe {
        let actions = task.Definition()?.Actions()?;
        let mut count = 0;
        actions.Count(&mut count)?;
        need(count == 1)?;
        let action: IExecAction = actions.get_Item(1)?.cast()?;
        let (mut path, mut args, mut directory) = (BSTR::new(), BSTR::new(), BSTR::new());
        action.Path(&mut path)?;
        action.Arguments(&mut args)?;
        action.WorkingDirectory(&mut directory)?;
        need(
            same(Path::new(&path.to_string()), &worker(p))
                && same(Path::new(&directory.to_string()), &p.support)
                && args == ARGUMENT,
        )
    }
}

pub(super) fn register(p: &Paths) -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let (service, root) = scheduler()?;
    let at = (OffsetDateTime::now_utc() + time::Duration::seconds(10))
        .replace_nanosecond(0)
        .map_err(|_| INVALID)?
        .format(&Rfc3339)
        .map_err(|_| INVALID)?;
    unsafe {
        let task = service.NewTask(0)?;
        task.RegistrationInfo()?.SetDescription(&BSTR::from(
            "Restore the previous Remote Debugger release if an update is interrupted.",
        ))?;
        let settings = task.Settings()?;
        settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
        settings.SetStartWhenAvailable(VARIANT_TRUE)?;
        settings.SetExecutionTimeLimit(&BSTR::from("PT5M"))?;
        let triggers = task.Triggers()?;
        triggers.Create(TASK_TRIGGER_BOOT)?;
        let timer = triggers.Create(TASK_TRIGGER_TIME)?;
        timer.SetStartBoundary(&BSTR::from(at.as_str()))?;
        timer.Repetition()?.SetInterval(&BSTR::from("PT1M"))?;
        let action: IExecAction = task.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
        action.SetPath(&BSTR::from(worker(p).to_str().ok_or(INVALID)?))?;
        action.SetArguments(&BSTR::from(ARGUMENT))?;
        action.SetWorkingDirectory(&BSTR::from(p.support.to_str().ok_or(INVALID)?))?;
        let empty = VARIANT::default();
        let registered = root.RegisterTaskDefinition(
            &BSTR::from(NAME),
            &task,
            TASK_CREATE_OR_UPDATE.0,
            &VARIANT::from("SYSTEM"),
            &empty,
            TASK_LOGON_SERVICE_ACCOUNT,
            &empty,
        )?;
        verify(p, &registered)
    }
}

pub(super) fn update(p: &Paths, run: bool) -> io::Result<()> {
    let _apartment = Apartment::open()?;
    let (_service, root) = scheduler()?;
    unsafe {
        let name = BSTR::from(NAME);
        let task = root.GetTask(&name)?;
        verify(p, &task)?;
        if run {
            task.Run(&VARIANT::default())?;
        } else {
            root.DeleteTask(&name, 0)?;
        }
    }
    Ok(())
}
