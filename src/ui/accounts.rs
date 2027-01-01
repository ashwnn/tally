use super::{theme, FinanceApp};
use crate::models::Account;
use egui::{vec2, Align2, Color32, FontId, RichText, Sense, Ui};

pub(super) fn short_name(name: &str) -> &str {
    match name.rsplit_once(" ••") {
        Some((label, digits))
            if digits.len() == 4 && digits.bytes().all(|c| c.is_ascii_digit()) =>
        {
            label
        }
        _ => name,
    }
}

pub(super) fn name(account: &Account, all: &[Account]) -> String {
    let name = short_name(&account.nickname);
    let same_name = all.iter().filter(|a| short_name(&a.nickname) == name);
    if same_name.clone().count() > 1 {
        let index = same_name.filter(|a| a.id < account.id).count() + 1;
        format!("{name} {index}")
    } else {
        name.to_owned()
    }
}

fn mark(ui: &mut Ui, institution: &str) {
    let (rect, response) = ui.allocate_exact_size(vec2(30., 24.), Sense::hover());
    let bank = institution.to_ascii_lowercase();
    let (text, fill, ink) = if bank.starts_with("rbc") || bank.starts_with("royal bank") {
        (
            "RBC",
            Color32::from_rgb(0, 68, 143),
            Color32::from_rgb(255, 217, 69),
        )
    } else if bank.starts_with("amex") || bank.starts_with("american express") {
        ("AMEX", Color32::from_rgb(0, 111, 207), Color32::WHITE)
    } else {
        (
            "BANK",
            ui.visuals().selection.bg_fill,
            ui.visuals().text_color(),
        )
    };
    ui.painter().rect_filled(rect, 4., fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(if text == "RBC" { 11. } else { 9. }),
        ink,
    );
    response.on_hover_text(institution);
}

pub(super) fn label(ui: &mut Ui, account: &Account, all: &[Account]) {
    ui.spacing_mut().item_spacing.x = 6.;
    mark(ui, &account.institution);
    let name = name(account, all);
    let label = name
        .strip_prefix(&format!("{} ", account.institution))
        .unwrap_or(&name);
    ui.add(egui::Label::new(label).truncate())
        .on_hover_text(name);
}

pub(super) fn editor(app: &mut FinanceApp, ui: &mut Ui, accounts: &[Account]) {
    ui.label(RichText::new("Give each account a name you recognize, like Everyday or Travel. This won’t change how statements match.").color(theme::subtle_text_color(app.dark_mode)));
    for a in accounts {
        ui.push_id(a.id, |ui| {
            ui.horizontal_wrapped(|ui| {
                mark(ui, &a.institution);
                ui.label(format!(
                    "{} {} · ends in {}",
                    a.institution, a.account_type, a.last4
                ));
                let buf = app
                    .settings_state
                    .account_rename_bufs
                    .entry(a.id)
                    .or_insert_with(|| short_name(&a.nickname).to_owned());
                let edit = ui.add(
                    egui::TextEdit::singleline(buf)
                        .desired_width(200.)
                        .char_limit(48),
                );
                let name = buf.trim().to_owned();
                let valid = !name.is_empty() && name != short_name(&a.nickname);
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui
                    .add_enabled(valid, egui::Button::new("Save name"))
                    .clicked()
                    || (valid && enter)
                {
                    match app.db.update_account_nickname(a.id, &name) {
                        Ok(()) => {
                            app.settings_state.account_rename_bufs.remove(&a.id);
                            app.mark_dirty();
                            app.set_toast(format!("Account renamed to {name}"), false);
                        }
                        Err(e) => app.set_toast(format!("Could not rename account: {e}"), true),
                    }
                }
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Database, models::AccountType};
    #[test]
    fn names_distinguish_cards_and_survive_reimport() {
        let db = Database::open_in_memory().unwrap();
        let card = |last| {
            db.upsert_account("RBC", AccountType::CreditCard, last, None, "CAD")
                .unwrap()
        };
        let cards = [card("1111"), card("2222")];
        assert_eq!(name(&cards[0], &cards), "RBC Credit Card 1");
        assert_eq!(name(&cards[1], &cards), "RBC Credit Card 2");
        db.update_account_nickname(cards[1].id, "Travel").unwrap();
        assert_eq!(card("2222").nickname, "Travel");
        assert_eq!(db.list_accounts().unwrap().len(), 2);
    }
}
