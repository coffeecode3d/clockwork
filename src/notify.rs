//! Posting notifications and taking their buttons, for the window and the
//! alarm daemon alike.
//!
//! An alarm notification carries Open, Snooze and Dismiss actions; the
//! process that posted it listens for `ActionInvoked` and acts on them.

use std::collections::HashMap;

use zbus::Connection;
use zbus::zvariant::Value;

pub const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
const ICON: &str = "io.github.coffeecode3d.Clockwork";

/// What a notification is for: its buttons and how urgent it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A push message or other short message.
    Plain,
    /// A ringing alarm.
    Alarm,
    /// A finished countdown.
    Timer,
}

/// Posts one notification and returns its id.
pub async fn post(
    connection: &Connection,
    summary: &str,
    body: &str,
    kind: Kind,
) -> zbus::Result<u32> {
    let actions: Vec<&str> = match kind {
        Kind::Plain => vec!["default", "Open"],
        Kind::Alarm => vec!["default", "Open", "snooze", "Snooze", "stop", "Dismiss"],
        Kind::Timer => vec!["default", "Open", "stop", "Dismiss"],
    };
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    if kind != Kind::Plain {
        // Critical: the shell keeps it up and does not silence it as a normal
        // message would be.
        hints.insert("urgency", Value::from(2u8));
        hints.insert(
            "category",
            Value::from(match kind {
                Kind::Alarm => "alarm",
                _ => "timer",
            }),
        );
    }
    // Zero: it stays until it is dismissed.
    let reply = connection
        .call_method(
            Some(NOTIFICATIONS),
            PATH,
            Some(NOTIFICATIONS),
            "Notify",
            &("Clock", 0u32, ICON, summary, body, actions, hints, 0i32),
        )
        .await?;
    reply.body().deserialize()
}

/// A short note with no actions, for something that just happened (an alarm
/// snoozed): it fades by itself instead of waiting to be dismissed.
pub async fn post_note(connection: &Connection, summary: &str, body: &str) -> zbus::Result<u32> {
    let actions: Vec<&str> = Vec::new();
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = connection
        .call_method(
            Some(NOTIFICATIONS),
            PATH,
            Some(NOTIFICATIONS),
            "Notify",
            &("Clock", 0u32, ICON, summary, body, actions, hints, 4000i32),
        )
        .await?;
    reply.body().deserialize()
}

/// The notification server's signals (`ActionInvoked`, `NotificationClosed`),
/// for a process that posted a notification. Check `message.member()`.
pub async fn signal_stream(connection: &Connection) -> zbus::Result<zbus::MessageStream> {
    use zbus::message::Type;
    let rule = zbus::MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(NOTIFICATIONS)?
        .build();
    zbus::MessageStream::for_match_rule(rule, connection, None).await
}

/// Takes a notification back, as when its alarm is handled elsewhere.
pub async fn close(connection: &Connection, id: u32) {
    let _ = connection
        .call_method(
            Some(NOTIFICATIONS),
            PATH,
            Some(NOTIFICATIONS),
            "CloseNotification",
            &(id,),
        )
        .await;
}
