//! Desktop notifications through the freedesktop notification service.

/// Sends one notification off the caller's thread; a session without a
/// notification service only logs it.
pub(crate) fn send(summary: &str, body: &str) {
    let summary = summary.to_owned();
    let body = body.to_owned();
    drake_core::TOKIO.spawn_blocking(move || {
        if let Err(e) = notify(&summary, &body) {
            tracing::warn!(target: "draked::jobs", %summary, "desktop notification not sent: {e}");
        } else {
            tracing::info!(target: "draked::jobs", %summary, "desktop notification sent");
        }
    });
}

fn notify(summary: &str, body: &str) -> Result<(), gio::glib::Error> {
    use gio::glib::variant::ToVariant;
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)?;
    let hints = std::collections::HashMap::<String, gio::glib::Variant>::new();
    let args = (
        "Drake",
        0u32,
        "drake",
        summary,
        body,
        Vec::<String>::new(),
        hints,
        -1i32,
    )
        .to_variant();
    bus.call_sync(
        Some("org.freedesktop.Notifications"),
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        Some(&args),
        None,
        gio::DBusCallFlags::NONE,
        5000,
        gio::Cancellable::NONE,
    )?;
    Ok(())
}
