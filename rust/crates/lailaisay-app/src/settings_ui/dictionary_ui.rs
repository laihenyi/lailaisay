//! Dictionary pane + universal "修正上一句並學習" Quick-Fix card.
//!
//! Child of `settings_ui` so it reuses the window's private chrome helpers
//! (`pane_heading`, `switch_row`, `note`, `danger_note`, `secondary_button`, …).

use lailaisay_core::{
    extract_aligned_hunks, generate_dojo_prompts, is_likely_mishearing, CorrectionStore,
    DojoCategory, EntrySource, EntryType,
};

use super::*;

impl SettingsForm {
    pub(super) fn show_dictionary(&mut self, ui: &mut Ui, last_final: &str) -> FormAction {
        let mut action = FormAction::None;
        pane_heading(
            ui,
            "自訂辭典",
            "管理專有名詞與常見辨識修正。直接修正上一句即可教會辭典，並支援搜尋與封鎖誤學規則。",
        );

        switch_row(ui, &mut self.auto_learn_from_corrections, "自動學習");
        #[cfg(not(feature = "appstore"))]
        {
            switch_row(
                ui,
                &mut self.observe_post_paste_corrections,
                "貼上後觀察手動修正（12 秒，免重打自動學習）",
            );
        }
        switch_row(
            ui,
            &mut self.save_personal_corpus,
            "儲存本機修正語料（100% 本機，供日後個人化評測與微調）",
        );

        ui.add_space(4.0);
        action = merge_action(action, self.show_quick_fix_card(ui, last_final));
        ui.add_space(4.0);
        self.show_voice_dojo_section(ui);
        ui.add_space(4.0);

        let file_tools = egui::CollapsingHeader::new("匯入、匯出與檔案位置")
            .id_salt("dictionary_files")
            .show(ui, |ui| {
                ui.add_space(8.0);
                show_dictionary_file_card(
                    ui,
                    &lailaisay_core::custom_words_path(),
                    self.dictionary.entries.len(),
                );

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.spacing_mut().item_spacing.y = 8.0;
                    if dictionary_reveal_supported()
                        && tagged_secondary_button(ui, "lailaisay_dict_reveal", "在 Finder 顯示")
                            .clicked()
                    {
                        action = FormAction::RevealDictionary;
                    }
                    if tagged_secondary_button(ui, "lailaisay_dict_reload", "重新載入").clicked()
                    {
                        action = FormAction::ReloadDictionary;
                    }
                    if tagged_secondary_button(ui, "lailaisay_dict_import", "匯入…").clicked() {
                        action = FormAction::ImportDictionary;
                    }
                    if tagged_secondary_button(ui, "lailaisay_dict_export", "匯出…").clicked() {
                        action = FormAction::ExportDictionary;
                    }
                });
                note(ui, "匯入會合併同名原文。");
                if cfg!(target_os = "linux") {
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.dict_file_path)
                            .desired_width(ui.available_width())
                            .hint_text("或貼上 JSON 路徑"),
                    );
                }
            });
        let _ = ui.interact(
            file_tools.header_response.rect,
            Id::new("lailaisay_dict_file_tools"),
            Sense::hover(),
        );
        note(ui, "規則操作會立即儲存；可撤銷上次變更。");
        ui.add_space(6.0);
        let duplicate =
            self.dictionary.entries.iter().enumerate().any(|(i, e)| {
                Some(i) != self.editing_entry && e.original == self.new_original.trim()
            });
        let unsafe_digit_punct = is_unsafe_digit_list_to_punctuation(
            self.new_original.trim(),
            self.new_replacement.trim(),
        );
        ui.label(egui::RichText::new("新增規則").size(14.0).color(FG));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.add(
                egui::TextEdit::singleline(&mut self.new_original)
                    .desired_width(96.0)
                    .hint_text("原文"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.new_replacement)
                    .desired_width(96.0)
                    .hint_text("取代"),
            );
            if ui
                .add_enabled(
                    !duplicate
                        && !unsafe_digit_punct
                        && !self.new_original.trim().is_empty()
                        && !self.new_replacement.trim().is_empty(),
                    egui::Button::new(if self.editing_entry.is_some() {
                        "更新規則"
                    } else {
                        "新增"
                    }),
                )
                .clicked()
            {
                let o = self.new_original.trim();
                let r = self.new_replacement.trim();
                if !o.is_empty() && !r.is_empty() && !is_unsafe_digit_list_to_punctuation(o, r) {
                    self.dictionary_undo = Some(self.dictionary.clone());
                    if let Some(index) = self.editing_entry.take() {
                        if let Some(entry) = self.dictionary.entries.get_mut(index) {
                            entry.original = o.into();
                            entry.replacement = r.into();
                        }
                    } else {
                        self.dictionary
                            .add_entry(CustomWordEntry::replacement(o, r));
                    }
                    self.new_original.clear();
                    self.new_replacement.clear();
                    action = FormAction::SaveDictionary;
                }
            }
            if secondary_button(ui, "加入上次 STT→定稿").clicked() {
                action = FormAction::PromoteLast;
            }
        });
        if duplicate {
            danger_note(ui, "此原文已有規則，請搜尋並編輯原規則。");
        }
        if unsafe_digit_punct {
            danger_note(ui, "數字列表不能被取代成標點，以免把 B12345 這類編號改壞。");
        }
        if self.editing_entry.is_some() && ui.button("取消編輯").clicked() {
            self.editing_entry = None;
            self.new_original.clear();
            self.new_replacement.clear();
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(format!("{} 條規則", self.dictionary.entries.len()));
            ui.add(
                egui::TextEdit::singleline(&mut self.dictionary_search)
                    .hint_text("搜尋原文或取代文字")
                    .desired_width(220.0),
            );
            if ui
                .add_enabled(
                    self.dictionary_undo.is_some(),
                    egui::Button::new("撤銷上次變更"),
                )
                .clicked()
            {
                self.dictionary = self.dictionary_undo.take().unwrap();
                self.editing_entry = None;
                action = FormAction::SaveDictionary;
            }
        });
        let query = self.dictionary_search.to_lowercase();
        let mut remove = None;
        let mut edit = None;
        let mut suppress = None;
        let mut visible = 0;
        for (index, entry) in self.dictionary.entries.iter().enumerate() {
            if !query.is_empty()
                && !entry.original.to_lowercase().contains(&query)
                && !entry.replacement.to_lowercase().contains(&query)
            {
                continue;
            }
            visible += 1;
            ui.push_id(entry.id, |ui| {
                ui.horizontal(|ui| {
                    let action_w = if entry.source == EntrySource::Learned {
                        186.0
                    } else {
                        130.0
                    };
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - action_w).max(140.0));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(egui::RichText::new(&entry.original).strong());
                            paint_rule_badge(
                                ui,
                                match entry.entry_type {
                                    EntryType::Prompt => "提示詞",
                                    EntryType::Replacement => "取代",
                                },
                                match entry.entry_type {
                                    EntryType::Prompt => Color32::from_rgb(104, 178, 255),
                                    EntryType::Replacement => Color32::from_rgb(185, 192, 202),
                                },
                            );
                            if entry.source == EntrySource::Learned {
                                paint_rule_badge(ui, "已學習", SUCCESS);
                            }
                            if !entry.is_enabled {
                                paint_rule_badge(ui, "已停用", DANGER);
                            }
                        });
                        if entry.entry_type == EntryType::Replacement {
                            ui.label(format!("→ {}", entry.replacement));
                        }
                    });
                    if entry.source == EntrySource::Learned && entry.is_enabled {
                        if ui.button("封鎖").clicked() {
                            suppress = Some(entry.id);
                        }
                    }
                    if ui.button("編輯").clicked() {
                        edit = Some(index);
                    }
                    if ui.button("刪除").clicked() {
                        remove = Some(index);
                    }
                });
                ui.separator();
            });
        }
        if visible == 0 {
            note(ui, "沒有符合的規則");
        }
        if let Some(id) = suppress {
            action = FormAction::SuppressLearned(id);
        }
        if let Some(index) = edit {
            let entry = &self.dictionary.entries[index];
            self.new_original = entry.original.clone();
            self.new_replacement = entry.replacement.clone();
            self.editing_entry = Some(index);
            ui.scroll_to_rect(ui.min_rect(), Some(Align::Min));
        }
        if let Some(index) = remove {
            self.dictionary_undo = Some(self.dictionary.clone());
            self.dictionary.entries.remove(index);
            self.editing_entry = None;
            action = FormAction::SaveDictionary;
        }
        action
    }

    fn show_quick_fix_card(&mut self, ui: &mut Ui, last_final: &str) -> FormAction {
        let mut action = FormAction::None;
        let last_trimmed = last_final.trim();
        if !last_trimmed.is_empty() && self.quick_fix_source != last_trimmed {
            self.quick_fix_source = last_trimmed.to_string();
            self.quick_fix_draft = last_trimmed.to_string();
            self.quick_fix_save_corpus = self.save_personal_corpus;
        }

        let card = Frame::new()
            .fill(GLASS_FILL)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(ROUND_CTL as u8))
            .inner_margin(egui::Margin::same(10));
        card.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new("修正上一句並學習")
                    .size(14.0)
                    .strong()
                    .color(FG),
            );
            if last_trimmed.is_empty() {
                note(
                    ui,
                    "說完一句話後，可在此直接修正錯字並教會辭典（同步更新剪貼簿，沙盒版亦適用）。",
                );
                return;
            }
            note(
                ui,
                "直接修改下方的上一句辨識結果；按「套用並學習」會更新剪貼簿，並立即記住近音專詞修正。",
            );
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::multiline(&mut self.quick_fix_draft)
                    .desired_rows(2)
                    .desired_width(ui.available_width())
                    .hint_text("修改上一句辨識文字…"),
            );

            let hunks = extract_aligned_hunks(last_trimmed, self.quick_fix_draft.trim());
            let changed = !self.quick_fix_draft.trim().is_empty()
                && self.quick_fix_draft.trim() != last_trimmed;
            if !hunks.is_empty() {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(egui::RichText::new("偵測修正：").size(12.0).color(MUTED));
                    for h in &hunks {
                        let phonetic = is_likely_mishearing(&h.original, &h.corrected);
                        let label = format!("{} → {}", h.original, h.corrected);
                        let color = if phonetic { SUCCESS } else { WARN };
                        paint_rule_badge(ui, &label, color);
                    }
                });
            }

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if ui
                    .add_enabled(
                        changed,
                        egui::Button::new("套用並學習"),
                    )
                    .clicked()
                {
                    action = FormAction::ApplyQuickFix;
                }
                if changed && secondary_button(ui, "還原").clicked() {
                    self.quick_fix_draft = last_trimmed.to_string();
                }
                ui.checkbox(&mut self.quick_fix_save_corpus, "同時存為本機語料");
            });
        });
        action
    }

    fn show_voice_dojo_section(&mut self, ui: &mut Ui) {
        egui::CollapsingHeader::new("個人語音練習（選用・本機語料收集）")
            .id_salt("dictionary_voice_dojo")
            .show(ui, |ui| {
                ui.add_space(4.0);
                note(
                    ui,
                    "開啟「儲存本機修正語料」後，按住熱鍵朗讀下方練習句並於卡片確認，即可在本機累積專屬語音語料（100% 不上傳）。",
                );
                let store = CorrectionStore::load_default();
                let prompts = generate_dojo_prompts(&store, &self.dictionary, 5);
                ui.add_space(4.0);
                for prompt in &prompts {
                    let badge_color = match prompt.category {
                        DojoCategory::FrequentCorrection => WARN,
                        DojoCategory::CustomVocabulary => Color32::from_rgb(104, 178, 255),
                        DojoCategory::ZhTwPhonetic => SUCCESS,
                        DojoCategory::MixedCodeSwitch => Color32::from_rgb(185, 192, 202),
                    };
                    Frame::new()
                        .fill(GLASS_FILL)
                        .stroke(Stroke::new(1.0_f32, BORDER))
                        .corner_radius(CornerRadius::same(ROUND_CTL as u8))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                paint_rule_badge(ui, prompt.category.zh_label(), badge_color);
                                ui.label(egui::RichText::new(&prompt.note).size(11.0).color(MUTED));
                            });
                            ui.add_space(2.0);
                            ui.label(egui::RichText::new(&prompt.sentence).size(13.0).color(FG));
                        });
                    ui.add_space(4.0);
                }
                #[cfg(not(feature = "appstore"))]
                {
                    note(
                        ui,
                        "離線微調（需至少 30–100 句本機語料）：python3 rust/scripts/train-personal-asr.py --general-manifest <真實音檔.jsonl>",
                    );
                }
            });
    }
}

fn paint_rule_badge(ui: &mut Ui, label: &str, color: Color32) {
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26);
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, color.linear_multiply(0.55)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).size(11.0).color(color));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_fix_card_renders_diff_and_respects_appstore_gate() {
        let mut settings = LailaisaySettings::default();
        settings.save_personal_corpus = false;
        let mut form = SettingsForm::from_settings(&settings);
        form.pane = SettingsSection::Dict;
        let mut learned = CustomWordEntry::replacement("當則", "當責");
        learned.source = EntrySource::Learned;
        form.dictionary.add_entry(learned);
        form.dictionary.add_entry(CustomWordEntry::prompt("燈塔學校"));

        let ctx = egui::Context::default();
        let view = SettingsView {
            live_status: "idle",
            stt_note: "resident: qwen3-asr",
            stt_warning: "",
            last_llm: None,
            last_raw: "我們強調當則的文化",
            last_final: "我們強調當則的文化",
        };
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            form.show_window(ctx, &view);
        });
        assert_eq!(form.quick_fix_draft, "我們強調當則的文化");
        form.quick_fix_draft = "我們強調當責的文化".into();
        let hunks = extract_aligned_hunks(view.last_final, &form.quick_fix_draft);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].original, "當則");
        assert_eq!(hunks[0].corrected, "當責");
    }
}
