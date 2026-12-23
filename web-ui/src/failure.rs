//! The page shown in the apps when the ano inside them cannot start, with
//! a way to start it again without the config file.

use crate::{app::App, host};
use naui::{Align, ButtonRole, Orientation, Padding, Stack, TextColor, TextStyle};
use std::rc::Rc;

/// The page shown when ano cannot start or answer, as with a config file
/// it cannot read.
pub fn show_failure(app: &Rc<App>, error: &str) {
    app.begin_view();
    let build = || -> naui::Result<Stack> {
        let ui = &app.ui;
        let page = ui.stack(Orientation::Vertical)?;
        page.set_spacing(12.0);
        page.set_padding(Padding::all(16.0));
        page.set_align(Align::Fill);
        let heading = ui.label("ano を起動できませんでした")?;
        heading.set_style(TextStyle::Title);
        page.append(&heading);
        let message = ui.label(error)?;
        message.set_wrap(true);
        message.set_selectable(true);
        message.set_color(TextColor::Danger);
        page.append(&message);
        let buttons = ui.flow()?;
        buttons.set_spacing(8.0, 8.0);
        let again = ui.button("もう一度")?;
        again.set_role(ButtonRole::Primary);
        let aside = ui.button("設定ファイルを退避して起動し直す")?;
        buttons.append(&again);
        buttons.append(&aside);
        page.append(&buttons);
        let note = ui.label(if crate::platform::IOS {
            "退避した設定ファイルは、ファイルアプリでは見えないアプリのデータに config.broken-（日時）.toml として残ります。"
        } else {
            "退避した設定ファイルは、同じフォルダに config.broken-（日時）.toml として残ります。"
        })?;
        note.set_wrap(true);
        note.set_style(TextStyle::Caption);
        note.set_color(TextColor::Secondary);
        page.append(&note);
        for (button, set_aside) in [(&again, false), (&aside, true)] {
            let owner = Rc::clone(app);
            button.on_click(move || {
                let app = Rc::clone(&owner);
                owner.spawn(async move {
                    match host::restart(None, set_aside).await {
                        Ok(()) => app.reload(),
                        Err(error) => show_failure(&app, &error),
                    }
                });
            });
        }
        Ok(page)
    };
    match build() {
        Ok(page) => app.put_page(&page, crate::app::PAGE_WIDTH),
        Err(error) => crate::platform::log_error(&error.to_string()),
    }
}
