//! Complete Finance Tracker view hierarchy matching all 9 QML pages pixel-for-pixel.

use ft_core::app_state::TransactionView;
use ft_core::reconciliation::ImportRowView;
use ft_core::reporting::MissingFx;
use iced::widget::{Column, Row, Space, column, container, row, scrollable, stack, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Shadow};
use suite_ui::{ThemeTokens, styles};

use crate::neu::{neu_inset_sdf, neu_raised_soft, neu_raised_strong};
use crate::root::app_window_root;

use crate::state::{
    FinanceApp, ListKey, Message, ModalState, Page, account_type_label, freq_label, kind_label,
    tx_amount_text, tx_flow_text,
};
use crate::widgets::{
    CARD_PAD, CHOICE_FIELD_HEIGHT, COMPACT_ACTION_HEIGHT, DANGER, DEFAULT_WINDOW_STEP, FONT_BOLD,
    FONT_EXTRA_BOLD, GAP, WindowedListConfig, accent_note, action_btn, bounded_list, card,
    check_field, choice_field, data_row, data_row_height, empty_box, input_field, metric_card,
    note, section_tabs, windowed_list,
};

/// Static presentation geometry of each viewport-windowed list.
struct ListSpec {
    max_height: f32,
    empty_text: &'static str,
    window_step: usize,
}

impl ListKey {
    fn spec(self) -> ListSpec {
        let (max_height, empty_text, window_step) = match self {
            ListKey::Transactions => (700.0, "Nessuna transazione.", DEFAULT_WINDOW_STEP),
            // Heavy rows (2 pick_lists each): 3-row chunks keep ~10-13 live rows (~1.7-2.2x
            // viewport) instead of 16, cutting pick_list layout cost and cosmic-text buffer RAM.
            ListKey::ImportRows => (560.0, "Nessuna riga.", 3),
            ListKey::LoanPlan => (260.0, "Nessuna rata residua.", DEFAULT_WINDOW_STEP),
            ListKey::LoanPayments => (220.0, "Nessuna rata registrata.", DEFAULT_WINDOW_STEP),
            ListKey::ForecastOccurrences => {
                (420.0, "Nessuna occorrenza prevista.", DEFAULT_WINDOW_STEP)
            }
        };
        ListSpec {
            max_height,
            empty_text,
            window_step,
        }
    }
}

/// `Some(needs_date)` when a transaction row offers the reverse action.
fn tx_reverse_action(t: &TransactionView) -> Option<bool> {
    let needs_date = t.reversal_blocker.as_deref() == Some("BOUNDARY");
    (t.reversible || needs_date).then_some(needs_date)
}

/// Which controls an import-row line shows; drives both its rendering and its height.
#[derive(Clone, Copy)]
struct ImportRowMode {
    resolved: bool,
    can_post: bool,
}

impl ImportRowMode {
    fn actions_height(self) -> Option<f32> {
        if self.resolved {
            None
        } else if self.can_post {
            Some(CHOICE_FIELD_HEIGHT)
        } else {
            Some(COMPACT_ACTION_HEIGHT)
        }
    }
}

impl FinanceApp {
    fn import_row_mode(&self, r: &ImportRowView) -> ImportRowMode {
        let resolved = matches!(r.review_state.as_str(), "MATCHED" | "POSTED" | "IGNORED");
        let blocked = matches!(
            r.review_state.as_str(),
            "OUTSIDE_TRACKING" | "TRACKING_AMBIGUOUS" | "AMBIGUOUS"
        );
        let can_post = !resolved
            && !blocked
            && self
                .opt_import_row_kinds
                .get(&r.id)
                .is_some_and(|opts| !opts.is_empty());
        ImportRowMode { resolved, can_post }
    }

    /// Viewport-windowed list bound to the app-owned scroll offset and geometry of `key`;
    /// `row_height` must return the laid-out height of `render_item(idx)`.
    fn list_view<'a>(
        &self,
        key: ListKey,
        total_count: usize,
        row_height: impl Fn(usize) -> f32,
        render_item: impl FnMut(usize) -> Element<'a, Message>,
    ) -> Element<'a, Message> {
        let spec = key.spec();
        windowed_list(
            WindowedListConfig {
                scroll_id: key.scroll_id(),
                max_height: spec.max_height,
                empty_text: spec.empty_text,
                total_count,
                scroll_y: self.list_scroll.offset(key),
                window_step: spec.window_step,
            },
            row_height,
            move |y| Message::ListScrolled(key, y),
            render_item,
        )
    }

    pub fn view(&self) -> Element<'_, Message> {
        let base: Element<'_, Message> = if let Some(ref err) = self.boot_error {
            self.view_boot_error(err)
        } else if self.initial.as_ref().is_some_and(|i| i.needs_setup) {
            self.view_setup()
        } else if self.has_book() {
            self.view_shell()
        } else {
            container(text("Caricamento…").color(ThemeTokens::MUTED))
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .into()
        };

        // Keep the toast slot at a stable stack index so showing/dismissing a toast
        // never changes `layers.len()` and only damages the small toast rect (~1.5% of viewport).
        let toast_layer: Element<'_, Message> = match self.toast {
            Some((ref msg, bad, _)) => self.view_toast(msg, bad),
            None => Space::new()
                .width(Length::Shrink)
                .height(Length::Shrink)
                .into(),
        };
        let mut layers: Vec<Element<'_, Message>> = vec![base, toast_layer];

        if let Some(ref modal) = self.modal {
            layers.push(self.view_modal(modal));
        }

        app_window_root(
            self.redraw_epoch,
            stack(layers).width(Length::Fill).height(Length::Fill),
        )
    }

    fn view_boot_error<'a>(&'a self, err: &'a str) -> Element<'a, Message> {
        let body = column![
            note(err),
            note("I dettagli sono nel file di log. Puoi riprovare senza chiudere l'applicazione."),
            action_btn(
                "Riprova",
                Some(Message::RetryBoot),
                true,
                false,
                false,
                false,
                false
            ),
        ]
        .spacing(10);

        let box_card = container(card("ERRORE", "Impossibile caricare i dati", false, body))
            .width(Length::Fixed(520.0));
        container(box_card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    }

    fn view_setup(&self) -> Element<'_, Message> {
        let body = column![
            input_field(
                "Nome",
                &self.setup_user,
                "Il tuo nome",
                Message::SetupUserChanged
            ),
            input_field(
                "Book",
                &self.setup_book,
                "Personale",
                Message::SetupBookChanged
            ),
            choice_field(
                "Valuta base",
                &self.opt_currencies_all,
                &self.setup_currency,
                Message::SetupCurrencySelected,
            ),
            action_btn(
                "Crea book",
                Some(Message::SetupSubmit),
                true,
                false,
                false,
                false,
                true
            ),
        ]
        .spacing(10);

        let box_card = container(card("PRIMO AVVIO", "Configura il tuo book", false, body))
            .width(Length::Fixed(460.0));
        container(box_card)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    }

    fn view_shell(&self) -> Element<'_, Message> {
        let book_name = self
            .snapshot
            .as_ref()
            .map(|s| s.book.name.as_str())
            .unwrap_or("");

        // ---- Left Sidebar (exact 210px width, 28px radius, 14/18px padding) ----
        let header = column![
            text("Finance Tracker")
                .size(15)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
            text(book_name).size(12).color(ThemeTokens::TEXT_MUTED),
        ]
        .spacing(2)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
            left: 6.0,
        });

        let mut nav_col = Column::new().spacing(9).width(Length::Fill);
        for p in Page::ALL {
            nav_col = nav_col.push(action_btn(
                p.label(),
                Some(Message::SelectPage(p)),
                false,
                self.page == p,
                false,
                true,
                true,
            ));
        }

        let dot_color = if self.busy {
            ThemeTokens::ACCENT
        } else {
            ThemeTokens::MUTED
        };
        let status_dot = text("●").size(10).color(dot_color);
        let status_inner = row![
            status_dot,
            column![
                note(if self.busy {
                    "Operazione in corso"
                } else {
                    "Backend"
                }),
                text(&self.status_text)
                    .size(12)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
            ]
            .spacing(2),
        ]
        .spacing(9)
        .align_y(Alignment::Center)
        .padding(Padding::new(12.0));

        let status_box = neu_inset_sdf(status_inner)
            .radius(ThemeTokens::CONTROL_RADIUS)
            .depth(3.0)
            .width(Length::Fill)
            .height(Length::Fixed(56.0));

        let sidebar_col = column![
            header,
            nav_col,
            Space::new().height(Length::Fill),
            status_box
        ]
        .spacing(20)
        .width(Length::Fill)
        .height(Length::Fill);

        let sidebar = neu_raised_strong(sidebar_col)
            .radius(ThemeTokens::PANEL_RADIUS)
            .borderless(true)
            .padding(Padding::from([18.0, 14.0]))
            .width(Length::Fixed(210.0))
            .height(Length::Fill);

        // ---- Right Content Area ----
        // Render the maintenance notice in a fixed-height center slot of `top_bar` so toggling
        // maintenance mode never shifts `scroller` vertically or forces a 100% viewport repaint.
        let maintenance_slot: Element<'_, Message> = if self.maintenance {
            let banner_txt = container(
                text("Operazione sui dati in corso… le modifiche sono temporaneamente bloccate.")
                    .size(12)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::ACCENT),
            )
            .padding(Padding::from([0.0, 14.0]))
            .height(Length::Fixed(32.0))
            .center_y(Length::Fill);
            neu_inset_sdf(banner_txt)
                .radius(ThemeTokens::CONTROL_RADIUS)
                .depth(3.0)
                .selected(true)
                .focused(true)
                .height(Length::Fixed(32.0))
                .into()
        } else {
            Space::new()
                .width(Length::Shrink)
                .height(Length::Fixed(32.0))
                .into()
        };

        let top_bar = row![
            text(self.page.kicker())
                .size(11)
                .font(FONT_EXTRA_BOLD)
                .color(ThemeTokens::ACCENT),
            Space::new().width(Length::Fill),
            maintenance_slot,
            Space::new().width(Length::Fill),
            action_btn(
                "Aggiorna",
                Some(Message::RefreshAll),
                false,
                false,
                true,
                false,
                false
            ),
        ]
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill);

        let right_col = Column::new()
            .spacing(16)
            .width(Length::Fill)
            .height(Length::Fill)
            .push(top_bar);

        let page_body = match self.page {
            Page::Dashboard => self.view_dashboard(),
            Page::Transactions => self.view_transactions(),
            Page::Accounts => self.view_accounts(),
            Page::Budgets => self.view_budgets(),
            Page::Forecast => self.view_forecast(),
            Page::Loans => self.view_loans(),
            Page::Scheduled => self.view_scheduled(),
            Page::Tools => self.view_tools(),
        };

        let scroller = scrollable(
            container(page_body)
                .padding(Padding::from([4.0, 8.0]))
                .width(Length::Fill),
        )
        .height(Length::Fill)
        .width(Length::Fill)
        .style(styles::neu_scrollbar);

        let right_col = right_col.push(scroller);

        let shell = row![sidebar, right_col]
            .spacing(24)
            .width(Length::Fill)
            .height(Length::Fill);

        container(shell)
            .padding(Padding::new(18.0))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    // ---- 1. DASHBOARD ----
    fn view_dashboard(&self) -> Element<'_, Message> {
        let mut col = Column::new().spacing(GAP).width(Length::Fill);

        let filters = row![
            input_field(
                "Dal",
                &self.dash_start,
                "AAAA-MM-GG",
                Message::DashStartChanged
            ),
            input_field("Al", &self.dash_end, "AAAA-MM-GG", Message::DashEndChanged),
            input_field(
                "Patrimonio al",
                &self.dash_as_of,
                "AAAA-MM-GG",
                Message::DashAsOfChanged
            ),
            action_btn(
                "Applica",
                Some(Message::DashApply),
                true,
                false,
                false,
                false,
                false
            ),
        ]
        .spacing(GAP)
        .align_y(Alignment::End)
        .width(Length::Fill);
        col = col.push(card("", "", false, filters));

        let ccy = self
            .dash_report
            .as_ref()
            .map(|r| r.base_currency.as_str())
            .unwrap_or(self.base_currency());

        if let Some(ref rep) = self.dash_report
            && !rep.overview.missing_fx.is_empty()
        {
            col = col.push(missing_fx_card(
                "Reporting incompleto: tassi FX mancanti",
                &rep.overview.missing_fx,
            ));
        }

        let (nw, inc, exp, sr) = match self.dash_report.as_ref() {
            Some(r) => (
                self.fmt_money(r.overview.net_worth_minor, ccy),
                self.fmt_money(r.overview.income_minor, ccy),
                self.fmt_money(r.overview.expense_minor, ccy),
                self.fmt_bps(r.overview.saving_rate_bps),
            ),
            None => ("—".into(), "—".into(), "—".into(), "—".into()),
        };

        col = col.push(
            row![
                metric_card("Patrimonio netto", nw),
                metric_card("Entrate", inc),
                metric_card("Uscite", exp),
                metric_card("Saving rate", sr),
            ]
            .spacing(GAP)
            .width(Length::Fill),
        );

        let cf_items: Vec<Element<'_, Message>> = self
            .dash_report
            .as_ref()
            .map(|r| {
                r.cash_flow
                    .iter()
                    .map(|b| {
                        data_row(
                            &b.period,
                            format!(
                                "Entrate {} · Uscite {}",
                                self.fmt_money(b.income_minor, ccy),
                                self.fmt_money(b.expense_minor, ccy)
                            ),
                            "",
                            self.fmt_money(b.net_minor, ccy),
                            ThemeTokens::TEXT,
                            Vec::new(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let cat_items: Vec<Element<'_, Message>> = self
            .dash_report
            .as_ref()
            .map(|r| {
                r.categories
                    .iter()
                    .map(|c| {
                        data_row(
                            &c.path,
                            format!("{} movimenti", c.transaction_count),
                            "",
                            self.fmt_money(c.amount_minor, ccy),
                            ThemeTokens::TEXT,
                            Vec::new(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let merch_items: Vec<Element<'_, Message>> = self
            .dash_report
            .as_ref()
            .map(|r| {
                r.merchants
                    .iter()
                    .map(|m| {
                        data_row(
                            &m.name,
                            format!("{} movimenti", m.transaction_count),
                            "",
                            self.fmt_money(m.amount_minor, ccy),
                            ThemeTokens::TEXT,
                            Vec::new(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let tx_items: Vec<Element<'_, Message>> = self
            .snapshot
            .as_ref()
            .map(|s| {
                s.transactions
                    .iter()
                    .take(20)
                    .map(|t| self.view_tx_row(t, false))
                    .collect()
            })
            .unwrap_or_default();

        col = col.push(
            row![
                container(card(
                    "",
                    "Cash flow",
                    false,
                    bounded_list(320.0, "Nessun flusso nel periodo.", cf_items)
                ))
                .width(Length::FillPortion(1)),
                container(card(
                    "",
                    "Spese per categoria",
                    false,
                    bounded_list(320.0, "Nessuna spesa nel periodo.", cat_items)
                ))
                .width(Length::FillPortion(1)),
            ]
            .spacing(GAP)
            .width(Length::Fill),
        );

        col = col.push(
            row![
                container(card(
                    "",
                    "Merchant",
                    false,
                    bounded_list(320.0, "Nessun merchant nel periodo.", merch_items)
                ))
                .width(Length::FillPortion(1)),
                container(card(
                    "",
                    "Movimenti recenti",
                    false,
                    bounded_list(320.0, "Nessuna transazione.", tx_items)
                ))
                .width(Length::FillPortion(1)),
            ]
            .spacing(GAP)
            .width(Length::Fill),
        );

        col.into()
    }

    // ---- 2. TRANSACTIONS ----
    fn view_transactions(&self) -> Element<'_, Message> {
        let tabs = section_tabs(
            &["Spesa", "Entrata", "Giroconto"],
            self.tx_tab,
            Message::TxTabSelected,
        );

        let form: Element<'_, Message> = match self.tx_tab {
            0 => {
                let mut f = column![
                    choice_field(
                        "Conto",
                        &self.opt_balance_postable,
                        &self.exp_account,
                        Message::ExpAccountSelected
                    ),
                    choice_field(
                        "Categoria",
                        &self.opt_exp_counters,
                        &self.exp_category,
                        Message::ExpCategorySelected
                    ),
                    input_field(
                        "Merchant / destinatario",
                        &self.exp_payee_text,
                        "Opzionale",
                        Message::ExpPayeeChanged
                    ),
                ]
                .spacing(10);
                if !self.exp_payee_suggestions.is_empty() {
                    let mut sug_row = Row::new().spacing(6);
                    for s in &self.exp_payee_suggestions {
                        sug_row = sug_row.push(action_btn(
                            &s.name,
                            Some(Message::ExpPayeePicked(s.id, s.name.clone())),
                            false,
                            false,
                            true,
                            false,
                            false,
                        ));
                    }
                    f = f.push(sug_row);
                }
                let can_submit = !self.exp_account.is_empty() && !self.exp_category.is_empty();
                f.push(input_field(
                    "Importo",
                    &self.exp_amount,
                    "12,30",
                    Message::ExpAmountChanged,
                ))
                .push(input_field(
                    "Data",
                    &self.exp_date,
                    "AAAA-MM-GG",
                    Message::ExpDateChanged,
                ))
                .push(input_field(
                    "Ora opzionale",
                    &self.exp_time,
                    "HH:MM",
                    Message::ExpTimeChanged,
                ))
                .push(input_field(
                    "Descrizione",
                    &self.exp_desc,
                    "",
                    Message::ExpDescChanged,
                ))
                .push(action_btn(
                    "Registra spesa",
                    can_submit.then_some(Message::ExpSubmit),
                    true,
                    false,
                    false,
                    false,
                    false,
                ))
                .into()
            }
            1 => {
                let mut f = column![
                    choice_field(
                        "Conto di accredito",
                        &self.opt_balance_postable,
                        &self.inc_account,
                        Message::IncAccountSelected
                    ),
                    choice_field(
                        "Categoria di entrata",
                        &self.opt_inc_counters,
                        &self.inc_category,
                        Message::IncCategorySelected
                    ),
                    input_field(
                        "Pagatore",
                        &self.inc_payee_text,
                        "Opzionale",
                        Message::IncPayeeChanged
                    ),
                ]
                .spacing(10);
                if !self.inc_payee_suggestions.is_empty() {
                    let mut sug_row = Row::new().spacing(6);
                    for s in &self.inc_payee_suggestions {
                        sug_row = sug_row.push(action_btn(
                            &s.name,
                            Some(Message::IncPayeePicked(s.id, s.name.clone())),
                            false,
                            false,
                            true,
                            false,
                            false,
                        ));
                    }
                    f = f.push(sug_row);
                }
                let can_submit = !self.inc_account.is_empty() && !self.inc_category.is_empty();
                f.push(input_field(
                    "Importo",
                    &self.inc_amount,
                    "1800,00",
                    Message::IncAmountChanged,
                ))
                .push(input_field(
                    "Data",
                    &self.inc_date,
                    "AAAA-MM-GG",
                    Message::IncDateChanged,
                ))
                .push(input_field(
                    "Ora opzionale",
                    &self.inc_time,
                    "HH:MM",
                    Message::IncTimeChanged,
                ))
                .push(input_field(
                    "Descrizione",
                    &self.inc_desc,
                    "Stipendio",
                    Message::IncDescChanged,
                ))
                .push(action_btn(
                    "Registra entrata",
                    can_submit.then_some(Message::IncSubmit),
                    true,
                    false,
                    false,
                    false,
                    false,
                ))
                .into()
            }
            _ => {
                let can_submit = !self.trf_source.is_empty() && !self.trf_dest.is_empty();
                column![
                    note("Sposta denaro tra due conti della stessa valuta senza creare un'entrata o una spesa."),
                    choice_field("Da", &self.opt_balance_postable, &self.trf_source, Message::TrfSourceSelected),
                    choice_field("A", &self.opt_trf_counters, &self.trf_dest, Message::TrfDestSelected),
                    input_field("Importo", &self.trf_amount, "100,00", Message::TrfAmountChanged),
                    input_field("Data", &self.trf_date, "AAAA-MM-GG", Message::TrfDateChanged),
                    input_field("Ora opzionale", &self.trf_time, "HH:MM", Message::TrfTimeChanged),
                    input_field("Descrizione", &self.trf_desc, "", Message::TrfDescChanged),
                    action_btn(
                        "Registra giroconto",
                        can_submit.then_some(Message::TrfSubmit),
                        true,
                        false,
                        false,
                        false,
                        false,
                    ),
                ]
                .spacing(10)
                .into()
            }
        };

        let left = card(
            "",
            "Nuova transazione",
            false,
            column![tabs, form].spacing(12),
        );

        let tx_list = if let Some(s) = self.snapshot.as_ref() {
            let txs = &s.transactions;
            self.list_view(
                ListKey::Transactions,
                txs.len(),
                |idx| {
                    data_row_height(
                        true,
                        tx_reverse_action(&txs[idx]).map(|_| COMPACT_ACTION_HEIGHT),
                    )
                },
                |idx| self.view_tx_row(&txs[idx], true),
            )
        } else {
            empty_box(ListKey::Transactions.spec().empty_text)
        };

        let right = card(
            "",
            "Transazioni",
            false,
            column![note("Ultime 100 transazioni del book."), tx_list].spacing(10),
        );

        row![
            container(left).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    fn view_tx_row<'a>(
        &'a self,
        t: &'a TransactionView,
        with_actions: bool,
    ) -> Element<'a, Message> {
        let title = t
            .payee_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| kind_label(&t.kind));
        let flow = tx_flow_text(t);
        let subtitle = if t.description.is_empty() {
            flow
        } else {
            format!("{} · {}", t.description, flow)
        };
        let is_reversed = t.reversal_blocker.as_deref() == Some("REVERSED");
        let mut detail = format!("{} · {}", t.transaction_date, kind_label(&t.kind));
        if is_reversed {
            detail.push_str(" · stornata");
        }
        let val_color = if is_reversed {
            ThemeTokens::TEXT_MUTED
        } else {
            ThemeTokens::TEXT
        };
        let mut actions = Vec::new();
        if let Some(needs_date) = tx_reverse_action(t).filter(|_| with_actions) {
            actions.push(action_btn(
                if needs_date { "Storna…" } else { "Storna" },
                Some(Message::RequestReverseTx(
                    t.id,
                    needs_date,
                    t.transaction_date.clone(),
                )),
                false,
                false,
                true,
                false,
                false,
            ));
        }
        data_row(
            title,
            subtitle,
            detail,
            tx_amount_text(self, t),
            val_color,
            actions,
        )
    }

    // ---- 3. ACCOUNTS ----
    fn view_accounts(&self) -> Element<'_, Message> {
        let create_tabs = section_tabs(
            &["Conti e debiti", "Categorie"],
            self.acc_create_tab,
            Message::AccCreateTabSelected,
        );

        let create_form: Element<'_, Message> = if self.acc_create_tab == 0 {
            let mut col = column![
                row![
                    choice_field(
                        "Tipo",
                        &self.opt_acc_types,
                        &self.acc_type,
                        Message::AccTypeSelected
                    ),
                    action_btn(
                        "?",
                        Some(Message::AccToggleTypeHelp),
                        false,
                        false,
                        true,
                        false,
                        false
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::End),
            ]
            .spacing(10);
            if self.acc_type_help {
                col = col.push(note(
                    "Conto / disponibilità: denaro o credito che possiedi (conto corrente, contanti, deposito).\nDebito / passività: somme che devi (carta di credito, prestito, mutuo).\nIl saldo iniziale fotografa la situazione reale quando inizi a usare Finance Tracker.",
                ));
            }
            col.push(input_field("Nome", &self.acc_name, "Conto corrente", Message::AccNameChanged))
                .push(choice_field("Valuta", &self.opt_currencies_all, &self.acc_currency, Message::AccCurrencySelected))
                .push(input_field("Inizio monitoraggio", &self.acc_tracking_date, "AAAA-MM-GG", Message::AccTrackingDateChanged))
                .push(input_field("Ora opzionale", &self.acc_tracking_time, "HH:MM", Message::AccTrackingTimeChanged))
                .push(input_field("Saldo iniziale opzionale", &self.acc_opening_balance, "2500,00", Message::AccOpeningBalanceChanged))
                .push(choice_field("Tipo di saldo", &self.opt_opening_dirs, &self.acc_opening_dir, Message::AccOpeningDirSelected))
                .push(note("Inserisci solo il valore assoluto: il tipo di saldo stabilisce se il conto parte sopra o sotto zero. Lascia vuoto per partire da 0."))
                .push(check_field("Conto contenitore (non registrabile)", self.acc_placeholder, Message::AccPlaceholderToggled))
                .push(action_btn("Crea conto", Some(Message::AccSubmit), true, false, false, false, false))
                .into()
        } else {
            column![
                note("Le categorie classificano entrate e spese. Puoi inserirle sotto una categoria esistente per creare una gerarchia."),
                choice_field("Tipo", &self.opt_cat_types, &self.cat_type, Message::CatTypeSelected),
                input_field("Nome", &self.cat_name, "Alimentari", Message::CatNameChanged),
                choice_field("Categoria padre", &self.opt_cat_parents, &self.cat_parent, Message::CatParentSelected),
                check_field("Categoria contenitore (solo raggruppamento)", self.cat_placeholder, Message::CatPlaceholderToggled),
                action_btn("Crea categoria", Some(Message::CatSubmit), true, false, false, false, false),
            ]
            .spacing(10)
            .into()
        };

        let left = card(
            "",
            "Nuovo elemento",
            false,
            column![create_tabs, create_form].spacing(12),
        );

        let ov_tabs = section_tabs(
            &["Conti e debiti", "Categorie"],
            self.acc_overview_tab,
            Message::AccOverviewTabSelected,
        );

        let ov_list: Element<'_, Message> = if self.acc_overview_tab == 0 {
            let items: Vec<Element<'_, Message>> = self
                .snapshot
                .as_ref()
                .map(|s| {
                    s.accounts
                        .iter()
                        .filter(|a| a.account_type.is_balance())
                        .map(|a| {
                            let mut parts = vec![account_type_label(a.account_type).to_string()];
                            if let Some(ref c) = a.currency {
                                parts.push(c.clone());
                            }
                            if a.placeholder {
                                parts.push("contenitore".into());
                            }
                            if a.archived {
                                parts.push("archiviato".into());
                            }
                            let val = a
                                .balance_minor
                                .map(|b| {
                                    self.fmt_money(Some(b), a.currency.as_deref().unwrap_or(""))
                                })
                                .unwrap_or_default();
                            data_row(
                                &a.name,
                                parts.join(" · "),
                                "",
                                val,
                                if a.archived {
                                    ThemeTokens::TEXT_MUTED
                                } else {
                                    ThemeTokens::TEXT
                                },
                                vec![
                                    action_btn(
                                        "Rinomina",
                                        Some(Message::RequestRenameAccount(a.id, a.name.clone())),
                                        false,
                                        false,
                                        true,
                                        false,
                                        false,
                                    ),
                                    action_btn(
                                        if a.archived { "Ripristina" } else { "Archivia" },
                                        Some(Message::ToggleArchiveAccount(a.id, !a.archived)),
                                        false,
                                        false,
                                        true,
                                        false,
                                        false,
                                    ),
                                ],
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            bounded_list(360.0, "Nessun conto o debito.", items)
        } else {
            let mut cat_entries: Vec<(String, &ft_core::app_state::AccountView)> = self
                .snapshot
                .as_ref()
                .map(|s| {
                    s.accounts
                        .iter()
                        .filter(|a| a.account_type.is_category())
                        .map(|a| (self.category_path_for(a), a))
                        .collect()
                })
                .unwrap_or_default();
            cat_entries.sort_by(|a, b| {
                a.1.account_type
                    .as_str()
                    .cmp(b.1.account_type.as_str())
                    .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
            });
            let items: Vec<Element<'_, Message>> = cat_entries
                .into_iter()
                .map(|(path, a)| {
                    let mut sub = account_type_label(a.account_type).to_string();
                    if a.placeholder {
                        sub.push_str(" · contenitore");
                    }
                    if a.archived {
                        sub.push_str(" · archiviata");
                    }
                    data_row(
                        path,
                        sub,
                        "",
                        "",
                        ThemeTokens::TEXT,
                        vec![
                            action_btn(
                                "Rinomina",
                                Some(Message::RequestRenameAccount(a.id, a.name.clone())),
                                false,
                                false,
                                true,
                                false,
                                false,
                            ),
                            action_btn(
                                if a.archived { "Ripristina" } else { "Archivia" },
                                Some(Message::ToggleArchiveAccount(a.id, !a.archived)),
                                false,
                                false,
                                true,
                                false,
                                false,
                            ),
                        ],
                    )
                })
                .collect();
            bounded_list(360.0, "Nessuna categoria.", items)
        };

        let struct_card = card(
            "",
            "Struttura finanziaria",
            false,
            column![ov_tabs, ov_list].spacing(12),
        );

        let mut hist_col = column![
            choice_field(
                "Conto",
                &self.opt_balance_all,
                &self.hist_account,
                Message::HistAccountSelected
            ),
            row![
                input_field(
                    "Dal",
                    &self.hist_start,
                    "AAAA-MM-GG",
                    Message::HistStartChanged
                ),
                input_field("Al", &self.hist_end, "AAAA-MM-GG", Message::HistEndChanged),
                action_btn(
                    "Carica",
                    (!self.hist_account.is_empty()).then_some(Message::HistLoad),
                    true,
                    false,
                    false,
                    false,
                    false
                ),
            ]
            .spacing(10)
            .align_y(Alignment::End),
        ]
        .spacing(10);

        if let Some(ref h) = self.hist_report {
            hist_col = hist_col.push(
                text(format!("{} · {}", h.name, h.currency))
                    .size(14)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
            );
            let pts: Vec<Element<'_, Message>> = h
                .points
                .iter()
                .map(|pt| {
                    data_row(
                        &pt.date,
                        "",
                        self.fmt_money(Some(pt.balance_minor), &h.currency),
                        self.fmt_money(pt.base_value_minor, &h.base_currency),
                        ThemeTokens::TEXT,
                        Vec::new(),
                    )
                })
                .collect();
            hist_col = hist_col.push(bounded_list(260.0, "Nessun movimento nel periodo.", pts));
        }

        let hist_card = card("", "Storico conto", false, hist_col);
        let right = column![struct_card, hist_card]
            .spacing(GAP)
            .width(Length::Fill);

        row![
            container(left).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    // ---- 4. BUDGETS ----
    fn view_budgets(&self) -> Element<'_, Message> {
        let can_submit = !self.budget_category.is_empty();
        let left = card(
            "",
            "Budget mensile",
            false,
            column![
                note("Gli importi sono nella valuta base del book. Un budget su una categoria contenitore include tutte le sue sottocategorie."),
                input_field("Mese", &self.budget_period, "AAAA-MM", Message::BudgetPeriodChanged),
                choice_field("Categoria", &self.opt_budget_targets, &self.budget_category, Message::BudgetCategorySelected),
                input_field("Importo", &self.budget_amount, "300,00", Message::BudgetAmountChanged),
                row![
                    action_btn("Salva budget", can_submit.then_some(Message::BudgetSubmit), true, false, false, false, false),
                    action_btn("Mostra mese", Some(Message::BudgetReload), false, false, false, false, false),
                ]
                .spacing(10),
            ]
            .spacing(10),
        );

        let mut right_col = Column::new().spacing(GAP).width(Length::Fill);
        let ccy = self
            .budget_status
            .as_ref()
            .map(|r| r.base_currency.as_str())
            .unwrap_or(self.base_currency());

        if let Some(ref st) = self.budget_status
            && !st.missing_fx.is_empty()
        {
            right_col = right_col.push(missing_fx_card(
                "Budget incompleto: tassi FX mancanti",
                &st.missing_fx,
            ));
        }

        let summary = match self.budget_status.as_ref() {
            Some(st) => data_row(
                &st.period,
                format!(
                    "Budget {} · Speso {}",
                    self.fmt_money(Some(st.total_budget_minor), ccy),
                    self.fmt_money(st.total_spent_minor, ccy)
                ),
                "",
                format!("Residuo {}", self.fmt_money(st.total_remaining_minor, ccy)),
                ThemeTokens::TEXT,
                Vec::new(),
            ),
            None => Space::new().height(0).into(),
        };

        let items: Vec<Element<'_, Message>> = self
            .budget_status
            .as_ref()
            .map(|st| {
                st.budgets
                    .iter()
                    .map(|b| {
                        let rem_txt = match b.remaining_minor {
                            None => "FX mancante".to_string(),
                            Some(rem) => {
                                let f = self.fmt_money(Some(rem), ccy);
                                if b.over_budget == Some(true) {
                                    format!("Oltre di {}", f.trim_start_matches('−'))
                                } else {
                                    format!("Residuo {f}")
                                }
                            }
                        };
                        data_row(
                            &b.category_path,
                            format!(
                                "Utilizzo {} · {} / {}",
                                self.fmt_bps(b.usage_bps),
                                self.fmt_money(b.spent_minor, ccy),
                                self.fmt_money(Some(b.amount_minor), ccy)
                            ),
                            "",
                            rem_txt,
                            if b.over_budget == Some(true) {
                                DANGER
                            } else {
                                ThemeTokens::TEXT
                            },
                            vec![action_btn(
                                "Elimina",
                                Some(Message::BudgetDelete(b.id)),
                                false,
                                false,
                                true,
                                false,
                                false,
                            )],
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        right_col = right_col.push(card(
            "",
            "Stato del mese",
            false,
            column![
                summary,
                bounded_list(540.0, "Nessun budget per questo mese.", items)
            ]
            .spacing(10),
        ));

        row![
            container(left).width(Length::FillPortion(1)),
            container(right_col).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    // ---- 5. FORECAST ----
    fn view_forecast(&self) -> Element<'_, Message> {
        let mut col = Column::new().spacing(GAP).width(Length::Fill);

        let filters = column![
            row![
                input_field("Dal", &self.fc_start, "AAAA-MM-GG", Message::FcStartChanged),
                input_field("Al", &self.fc_end, "AAAA-MM-GG", Message::FcEndChanged),
                choice_field("Raggruppa", &self.opt_granularities, &self.fc_granularity, Message::FcGranularitySelected),
                action_btn("Calcola", Some(Message::FcApply), true, false, false, false, false),
            ]
            .spacing(GAP)
            .align_y(Alignment::End),
            note("Proiezione deterministica delle transazioni programmate attive e delle rate prestito contrattualmente note. I trasferimenti e la quota capitale delle rate sono neutri sul flusso netto del book; gli interessi sono il costo previsto. Per le valute estere ogni scadenza usa l'ultimo tasso FX noto alla sua data: il cambio futuro non viene previsto."),
        ]
        .spacing(10);
        col = col.push(card("", "", false, filters));

        let ccy = self
            .fc_report
            .as_ref()
            .map(|r| r.base_currency.as_str())
            .unwrap_or(self.base_currency());

        if let Some(ref rep) = self.fc_report
            && !rep.missing_fx.is_empty()
        {
            col = col.push(missing_fx_card(
                "Forecast incompleto: tassi FX mancanti",
                &rep.missing_fx,
            ));
        }

        let (m_in, m_out, m_net, m_occ) = match self.fc_report.as_ref() {
            Some(r) => (
                self.fmt_money(r.total_inflow_minor, ccy),
                self.fmt_money(r.total_outflow_minor, ccy),
                self.fmt_money(r.total_net_minor, ccy),
                format!(
                    "{} · {} trasferimenti",
                    r.occurrence_count, r.transfer_count
                ),
            ),
            None => ("—".into(), "—".into(), "—".into(), "—".into()),
        };

        col = col.push(
            row![
                metric_card("Entrate previste", m_in),
                metric_card("Uscite previste", m_out),
                metric_card("Netto previsto", m_net),
                metric_card("Occorrenze", m_occ),
            ]
            .spacing(GAP)
            .width(Length::Fill),
        );

        let b_items: Vec<Element<'_, Message>> = self
            .fc_report
            .as_ref()
            .map(|r| {
                r.buckets
                    .iter()
                    .map(|b| {
                        data_row(
                            &b.period,
                            format!(
                                "Entrate {} · Uscite {}",
                                self.fmt_money(b.inflow_minor, ccy),
                                self.fmt_money(b.outflow_minor, ccy)
                            ),
                            format!(
                                "{} occorrenze · {} transfer",
                                b.occurrence_count, b.transfer_count
                            ),
                            self.fmt_money(b.net_minor, ccy),
                            ThemeTokens::TEXT,
                            Vec::new(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let occ_list = if let Some(r) = self.fc_report.as_ref() {
            let occs = &r.occurrences;
            let plain = data_row_height(true, None);
            self.list_view(
                ListKey::ForecastOccurrences,
                occs.len(),
                |_| plain,
                |idx| {
                    let o = &occs[idx];
                    let val = if o.direction == "TRANSFER" {
                        self.fmt_money(Some(o.amount_minor), &o.currency)
                    } else {
                        self.fmt_money(o.base_amount_minor, ccy)
                    };
                    let sub = if o.currency != ccy {
                        format!(
                            "{} · origine {}",
                            o.kind,
                            self.fmt_money(Some(o.amount_minor), &o.currency)
                        )
                    } else {
                        o.kind.clone()
                    };
                    data_row(
                        if o.description.is_empty() {
                            &o.kind
                        } else {
                            &o.description
                        },
                        sub,
                        format!("{} · {}", o.due_date, o.direction),
                        val,
                        ThemeTokens::TEXT,
                        Vec::new(),
                    )
                },
            )
        } else {
            empty_box(ListKey::ForecastOccurrences.spec().empty_text)
        };

        col = col.push(
            row![
                container(card(
                    "",
                    "Flussi previsti",
                    false,
                    bounded_list(420.0, "Nessun flusso programmato nel periodo.", b_items)
                ))
                .width(Length::FillPortion(1)),
                container(card("", "Occorrenze previste", false, occ_list))
                    .width(Length::FillPortion(1)),
            ]
            .spacing(GAP)
            .width(Length::Fill),
        );

        col.into()
    }

    // ---- 6. LOANS ----
    fn view_loans(&self) -> Element<'_, Message> {
        let mut form = column![note(
            "Il capitale residuo è sempre il saldo reale del conto debito. Il piano è una proiezione derivata dal contratto, dalla storia dei tassi e dal ledger."
        )]
        .spacing(10);

        if self.opt_loan_liabilities.is_empty() {
            form = form.push(accent_note(
                "Per creare un prestito serve un conto di tipo Debito nella sezione Conti.",
            ));
        }

        form = form
            .push(input_field(
                "Nome",
                &self.loan_name,
                "Prestito personale",
                Message::LoanNameChanged,
            ))
            .push(choice_field(
                "Conto debito",
                &self.opt_loan_liabilities,
                &self.loan_liability,
                Message::LoanLiabilitySelected,
            ))
            .push(choice_field(
                "Modalità",
                &self.opt_loan_modes,
                &self.loan_mode,
                Message::LoanModeSelected,
            ))
            .push(choice_field(
                "Conto pagamenti",
                &self.opt_loan_payment_accs,
                &self.loan_payment_acc,
                Message::LoanPaymentAccSelected,
            ))
            .push(choice_field(
                "Categoria interessi",
                &self.opt_loan_interest_accs,
                &self.loan_interest_acc,
                Message::LoanInterestAccSelected,
            ))
            .push(choice_field(
                "Tipo tasso",
                &self.opt_loan_rate_types,
                &self.loan_rate_type,
                Message::LoanRateTypeSelected,
            ))
            .push(choice_field(
                "Ammortamento",
                &self.opt_loan_amort_types,
                &self.loan_amort_type,
                Message::LoanAmortTypeSelected,
            ))
            .push(choice_field(
                "Dopo pagamento personalizzato",
                &self.opt_loan_recasts,
                &self.loan_recast,
                Message::LoanRecastSelected,
            ))
            .push(input_field(
                "Tasso annuo iniziale %",
                &self.loan_rate,
                "5,25",
                Message::LoanRateChanged,
            ))
            .push(input_field(
                "Durata residua (mesi)",
                &self.loan_term,
                "12",
                Message::LoanTermChanged,
            ))
            .push(input_field(
                "Prima rata",
                &self.loan_first_due,
                "AAAA-MM-GG",
                Message::LoanFirstDueChanged,
            ));

        if self.loan_mode == "NEW_DISBURSEMENT" {
            form = form
                .push(choice_field(
                    "Conto di erogazione",
                    &self.opt_loan_funding_accs,
                    &self.loan_funding_acc,
                    Message::LoanFundingAccSelected,
                ))
                .push(input_field(
                    "Capitale",
                    &self.loan_principal,
                    "10000,00",
                    Message::LoanPrincipalChanged,
                ))
                .push(input_field(
                    "Data erogazione",
                    &self.loan_start_date,
                    "AAAA-MM-GG",
                    Message::LoanStartDateChanged,
                ));
        }

        let can_create = !self.loan_liability.is_empty()
            && !self.loan_mode.is_empty()
            && !self.loan_interest_acc.is_empty();
        form = form.push(action_btn(
            "Crea prestito",
            can_create.then_some(Message::LoanSubmit),
            true,
            false,
            false,
            false,
            false,
        ));

        let left = card("", "Nuovo prestito", false, form);

        let loan_items: Vec<Element<'_, Message>> = self
            .loans
            .iter()
            .map(|l| {
                let mut acts = vec![action_btn(
                    "Dettagli",
                    Some(Message::LoanSelectDetail(l.id)),
                    false,
                    false,
                    true,
                    false,
                    false,
                )];
                if !l.closed {
                    acts.push(action_btn(
                        "Registra rata",
                        Some(Message::LoanPostNext(l.id)),
                        true,
                        false,
                        true,
                        false,
                        false,
                    ));
                }
                data_row(
                    &l.name,
                    format!(
                        "{} · {} · {} · residuo {}",
                        l.rate_type.as_str(),
                        l.amortization_type.as_str(),
                        self.fmt_bps(l.current_annual_rate_bps),
                        self.fmt_money(Some(l.outstanding_principal_minor), &l.currency)
                    ),
                    if l.closed {
                        format!("{} pagamenti registrati", l.paid_installments)
                    } else {
                        format!(
                            "Prossima {} · max {} scadenze",
                            l.next_due_date.as_deref().unwrap_or("—"),
                            l.remaining_installments
                        )
                    },
                    if l.closed {
                        "ESTINTO".to_string()
                    } else {
                        self.fmt_money(Some(l.next_payment_minor), &l.currency)
                    },
                    ThemeTokens::TEXT,
                    acts,
                )
            })
            .collect();

        let list_card = card(
            "",
            "Prestiti",
            false,
            bounded_list(280.0, "Nessun prestito configurato.", loan_items),
        );

        let detail_body: Element<'_, Message> = if let Some(sel) = self
            .selected_loan_id
            .and_then(|id| self.loans.iter().find(|l| l.id == id))
        {
            let mut dcol = column![data_row(
                &sel.name,
                format!(
                    "{} · {} · {} · tasso {}",
                    sel.rate_type.as_str(),
                    sel.amortization_type.as_str(),
                    sel.recast_strategy.as_str(),
                    self.fmt_bps(sel.current_annual_rate_bps)
                ),
                format!(
                    "Residuo {}",
                    self.fmt_money(Some(sel.outstanding_principal_minor), &sel.currency)
                ),
                if sel.closed {
                    "ESTINTO".to_string()
                } else {
                    format!(
                        "Prossima {} · {}",
                        self.fmt_money(Some(sel.next_payment_minor), &sel.currency),
                        sel.next_due_date.as_deref().unwrap_or("—")
                    )
                },
                ThemeTokens::TEXT,
                Vec::new(),
            )]
            .spacing(10);

            if !sel.closed {
                dcol = dcol
                    .push(text("Pagamento personalizzato").size(14).font(FONT_BOLD).color(ThemeTokens::TEXT))
                    .push(note("Deve essere almeno pari alla prossima rata prevista. L'eccedenza è rimborso anticipato; importi inferiori vengono rifiutati."))
                    .push(
                        row![
                            input_field("Importo", &self.loan_custom_amount, "Importo", Message::LoanCustomAmountChanged),
                            choice_field("Ricalcolo", &self.opt_loan_custom_recasts, &self.loan_custom_recast, Message::LoanCustomRecastSelected),
                            action_btn("Registra pagamento", Some(Message::LoanPostCustom), true, false, false, false, false),
                        ]
                        .spacing(10)
                        .align_y(Alignment::End),
                    );

                if sel.rate_type == ft_domain::RateType::Variable {
                    dcol = dcol
                        .push(text("Nuovo tasso").size(14).font(FONT_BOLD).color(ThemeTokens::TEXT))
                        .push(note("Il piano usa l'ultima revisione effettiva nota fino a una nuova revisione esplicita."))
                        .push(
                            row![
                                input_field("Effettivo dal", &self.loan_var_eff_date, "AAAA-MM-GG", Message::LoanVarEffDateChanged),
                                input_field("Tasso annuo %", &self.loan_var_rate, "5,25", Message::LoanVarRateChanged),
                                action_btn("Salva revisione", Some(Message::LoanSaveVarRate), true, false, false, false, false),
                            ]
                            .spacing(10)
                            .align_y(Alignment::End),
                        );
                }
            }

            let plan_ccy = self
                .loan_plan
                .as_ref()
                .map(|p| p.currency.as_str())
                .unwrap_or(&sel.currency);
            let plan_list = if let Some(p) = self.loan_plan.as_ref() {
                let rows = &p.rows;
                let plain = data_row_height(true, None);
                self.list_view(
                    ListKey::LoanPlan,
                    rows.len(),
                    |_| plain,
                    |idx| {
                        let r = &rows[idx];
                        data_row(
                            format!("#{} · {}", r.installment_number, r.due_date),
                            format!(
                                "Capitale {} · Interessi {} · {}",
                                self.fmt_money(Some(r.principal_minor), plan_ccy),
                                self.fmt_money(Some(r.interest_minor), plan_ccy),
                                self.fmt_bps(Some(r.annual_rate_bps))
                            ),
                            "",
                            self.fmt_money(Some(r.payment_minor), plan_ccy),
                            ThemeTokens::TEXT,
                            Vec::new(),
                        )
                    },
                )
            } else {
                empty_box(ListKey::LoanPlan.spec().empty_text)
            };

            let rev_rows: Vec<Element<'_, Message>> = self
                .loan_revisions
                .iter()
                .map(|rv| {
                    data_row(
                        &rv.effective_date,
                        "",
                        "",
                        self.fmt_bps(Some(rv.annual_rate_bps)),
                        ThemeTokens::TEXT,
                        Vec::new(),
                    )
                })
                .collect();

            let plain = data_row_height(true, None);
            let pay_list = self.list_view(
                ListKey::LoanPayments,
                self.loan_payments.len(),
                |_| plain,
                |idx| {
                    let pm = &self.loan_payments[idx];
                    data_row(
                        format!("#{} · {}", pm.installment_number, pm.due_date),
                        format!(
                            "{} · capitale {} · interessi {} · {}",
                            pm.payment_kind,
                            self.fmt_money(Some(pm.principal_minor), plan_ccy),
                            self.fmt_money(Some(pm.interest_minor), plan_ccy),
                            self.fmt_bps(Some(pm.annual_rate_bps))
                        ),
                        "",
                        self.fmt_money(Some(pm.payment_minor), plan_ccy),
                        ThemeTokens::TEXT,
                        Vec::new(),
                    )
                },
            );

            dcol = dcol
                .push(
                    text("Piano residuo")
                        .size(14)
                        .font(FONT_BOLD)
                        .color(ThemeTokens::TEXT),
                )
                .push(plan_list);
            if let Some(ref p) = self.loan_plan {
                dcol = dcol.push(note(format!(
                    "Interessi residui previsti: {}",
                    self.fmt_money(Some(p.total_interest_minor), plan_ccy)
                )));
            }
            dcol.push(
                text("Storia tassi")
                    .size(14)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
            )
            .push(bounded_list(
                140.0,
                "Tasso fisso: nessuna revisione.",
                rev_rows,
            ))
            .push(
                text("Rate registrate")
                    .size(14)
                    .font(FONT_BOLD)
                    .color(ThemeTokens::TEXT),
            )
            .push(pay_list)
            .into()
        } else {
            note("Seleziona un prestito.")
        };

        let detail_card = card("", "Piano e pagamenti", false, detail_body);
        let right = column![list_card, detail_card]
            .spacing(GAP)
            .width(Length::Fill);

        row![
            container(left).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    // ---- 7. SCHEDULED ----
    fn view_scheduled(&self) -> Element<'_, Message> {
        let can_submit = !self.sched_source.is_empty() && !self.sched_counter.is_empty();
        let left = card(
            "",
            "Nuova transazione programmata",
            false,
            column![
                note(
                    "Il template non modifica il ledger finché una scadenza non viene registrata."
                ),
                choice_field(
                    "Tipo",
                    &self.opt_sched_kinds,
                    &self.sched_kind,
                    Message::SchedKindSelected
                ),
                choice_field(
                    "Conto",
                    &self.opt_balance_postable,
                    &self.sched_source,
                    Message::SchedSourceSelected
                ),
                choice_field(
                    "Contropartita",
                    &self.opt_sched_counters,
                    &self.sched_counter,
                    Message::SchedCounterSelected
                ),
                input_field(
                    "Importo",
                    &self.sched_amount,
                    "12,30",
                    Message::SchedAmountChanged
                ),
                choice_field(
                    "Frequenza",
                    &self.opt_sched_freqs,
                    &self.sched_freq,
                    Message::SchedFreqSelected
                ),
                input_field(
                    "Ogni",
                    &self.sched_interval,
                    "1",
                    Message::SchedIntervalChanged
                ),
                input_field(
                    "Prima scadenza",
                    &self.sched_start,
                    "AAAA-MM-GG",
                    Message::SchedStartChanged
                ),
                input_field(
                    "Fine opzionale",
                    &self.sched_end,
                    "AAAA-MM-GG",
                    Message::SchedEndChanged
                ),
                input_field(
                    "Descrizione",
                    &self.sched_desc,
                    "",
                    Message::SchedDescChanged
                ),
                action_btn(
                    "Crea programmazione",
                    can_submit.then_some(Message::SchedSubmit),
                    true,
                    false,
                    false,
                    false,
                    false
                ),
            ]
            .spacing(10),
        );

        let items: Vec<Element<'_, Message>> = self
            .schedules
            .iter()
            .map(|sv| {
                let s = &sv.schedule;
                let title = if s.description.is_empty() {
                    kind_label(s.kind.as_str()).to_string()
                } else {
                    s.description.clone()
                };
                let mut detail = format!("prossima {}", s.next_due_date);
                if let Some(ref e) = s.end_date {
                    detail.push_str(&format!(" · fine {e}"));
                }
                detail.push_str(if s.active {
                    " · Attiva"
                } else {
                    " · In pausa"
                });
                data_row(
                    title,
                    format!(
                        "{} → {} · {} × {}",
                        sv.source_account_name,
                        sv.counter_account_name,
                        freq_label(&s.frequency),
                        s.interval
                    ),
                    detail,
                    self.fmt_money(Some(s.amount_minor), &s.currency_code),
                    ThemeTokens::TEXT,
                    vec![
                        action_btn(
                            if s.active { "Pausa" } else { "Riattiva" },
                            Some(Message::SchedToggleActive(s.id, !s.active)),
                            false,
                            false,
                            true,
                            false,
                            false,
                        ),
                        action_btn(
                            "Registra dovute",
                            s.active.then_some(Message::SchedPostDue(Some(s.id))),
                            true,
                            false,
                            true,
                            false,
                            false,
                        ),
                    ],
                )
            })
            .collect();

        let right = card(
            "",
            "Scadenze",
            false,
            column![
                row![
                    input_field(
                        "Registra fino al",
                        &self.sched_as_of,
                        "AAAA-MM-GG",
                        Message::SchedAsOfChanged
                    ),
                    action_btn(
                        "Registra scadenze dovute",
                        Some(Message::SchedPostDue(None)),
                        true,
                        false,
                        false,
                        false,
                        false
                    ),
                ]
                .spacing(10)
                .align_y(Alignment::End),
                bounded_list(600.0, "Nessuna transazione programmata.", items),
            ]
            .spacing(12),
        );

        row![
            container(left).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    // ---- 8. TOOLS ----
    fn view_tools(&self) -> Element<'_, Message> {
        let tabs = section_tabs(
            &["Backup", "Riconciliazione", "Valute e cambi"],
            self.tools_tab,
            Message::ToolsTabSelected,
        );

        let body: Element<'_, Message> = match self.tools_tab {
            0 => self.view_tools_backup(),
            1 => self.view_tools_reconciliation(),
            _ => self.view_tools_fx(),
        };

        column![tabs, body].spacing(GAP).width(Length::Fill).into()
    }

    fn view_tools_backup(&self) -> Element<'_, Message> {
        let left_top = card(
            "",
            "Backup",
            false,
            column![
                note("I backup sono snapshot SQLite verificati. Creazione e verifica avvengono in background senza bloccare l'interfaccia. Vengono conservati gli ultimi 30 backup locali; i file esportati non vengono mai rimossi."),
                row![
                    action_btn("Crea backup locale", (!self.busy).then_some(Message::BackupCreate), true, false, false, false, false),
                    action_btn("Esporta backup…", (!self.busy).then_some(Message::BackupExport), false, false, false, false, false),
                    action_btn("Ripristina da file…", (!self.busy).then_some(Message::RequestExternalRestore), false, false, false, false, false),
                ]
                .spacing(8),
            ]
            .spacing(12),
        );

        let left_warn = card(
            "",
            "",
            true,
            column![
                text("Ripristino sicuro").size(14).font(FONT_BOLD).color(ThemeTokens::ACCENT),
                note("Prima di ogni ripristino viene creato automaticamente un backup dello stato corrente. Il file scelto viene verificato e, se necessario, migrato in staging prima di sostituire il database attivo. Durante il ripristino l'app entra in modalità manutenzione e non accetta modifiche."),
            ]
            .spacing(8),
        );

        let b_items: Vec<Element<'_, Message>> = self
            .backups
            .iter()
            .map(|b| {
                data_row(
                    &b.name,
                    format!(
                        "{} · {} · schema v{}",
                        b.modified_utc,
                        format_bytes(b.size_bytes),
                        b.schema_version
                    ),
                    "",
                    "",
                    ThemeTokens::TEXT,
                    vec![action_btn(
                        "Ripristina",
                        (!self.busy).then_some(Message::RequestManagedRestore(b.name.clone())),
                        false,
                        false,
                        true,
                        false,
                        false,
                    )],
                )
            })
            .collect();

        let right = card(
            "",
            "Backup locali",
            false,
            bounded_list(520.0, "Nessun backup locale.", b_items),
        );

        row![
            container(column![left_top, left_warn].spacing(GAP)).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    fn view_tools_reconciliation(&self) -> Element<'_, Message> {
        let can_imp = !self.import_account.is_empty() && !self.busy;
        let left_top = card(
            "",
            "Importa CSV bancario",
            false,
            column![
                note("Le righe importate restano separate dal ledger finché non le confermi. Il file viene scelto con il dialogo di sistema (UTF-8 o Windows-1252, max 10 MB / 10.000 righe)."),
                choice_field("Conto", &self.opt_balance_postable, &self.import_account, Message::ImportAccountSelected),
                input_field("Fonte / banca", &self.import_source, "Nome banca", Message::ImportSourceChanged),
                choice_field("Modalità", &self.opt_review_modes, &self.import_review_mode, Message::ImportReviewModeSelected),
                action_btn("Scegli CSV e importa…", can_imp.then_some(Message::ImportStartCsv), true, false, false, false, false),
            ]
            .spacing(10),
        );

        let batch_items: Vec<Element<'_, Message>> = self
            .import_batches
            .iter()
            .map(|b| {
                let opened = self.import_batch_id == Some(b.id);
                data_row(
                    &b.source_name,
                    format!(
                        "{} · {} · {} righe",
                        b.account_name, b.review_mode, b.row_count
                    ),
                    "",
                    if opened { "aperto" } else { "" },
                    ThemeTokens::ACCENT,
                    vec![action_btn(
                        "Apri",
                        Some(Message::ImportOpenBatch(b.id, 0)),
                        false,
                        false,
                        true,
                        false,
                        false,
                    )],
                )
            })
            .collect();

        let right_top = card(
            "",
            "Import recenti",
            false,
            bounded_list(300.0, "Nessun import.", batch_items),
        );

        let mut rows_body = Column::new().spacing(10).width(Length::Fill);
        if let Some(bid) = self.import_batch_id {
            const EMPTY_OPTS: &[crate::widgets::ChoiceOption] = &[];
            let row_height = |idx: usize| {
                let mode = self.import_row_mode(&self.import_rows[idx]);
                data_row_height(true, mode.actions_height())
            };
            let rows_list = self.list_view(
                ListKey::ImportRows,
                self.import_rows.len(),
                row_height,
                |idx| {
                    let r = &self.import_rows[idx];
                    let ImportRowMode { resolved, can_post } = self.import_row_mode(r);
                    let k_opts = self
                        .opt_import_row_kinds
                        .get(&r.id)
                        .map(|opts| opts.as_ref())
                        .unwrap_or(EMPTY_OPTS);
                    let c_opts = self
                        .opt_import_row_counters
                        .get(&r.id)
                        .map(|opts| opts.as_ref())
                        .unwrap_or(EMPTY_OPTS);
                    let rid = r.id;

                    let mut acts: Vec<Element<'_, Message>> = Vec::new();
                    if !resolved {
                        for c in &r.candidates {
                            let label = if !c.payee_name.is_empty() {
                                c.payee_name.as_str()
                            } else if !c.description.is_empty() {
                                c.description.as_str()
                            } else {
                                c.kind.as_str()
                            };
                            acts.push(action_btn(
                                format!("Collega #{} · {}", c.id, label),
                                Some(Message::ImportRowLink(rid, c.id)),
                                false,
                                false,
                                true,
                                false,
                                false,
                            ));
                        }
                    }
                    if can_post {
                        let sel_k = self
                            .import_row_kind
                            .get(&rid)
                            .map(String::as_str)
                            .unwrap_or("");
                        let sel_c = self
                            .import_row_counter
                            .get(&rid)
                            .map(String::as_str)
                            .unwrap_or("");
                        acts.push(
                            container(choice_field("", k_opts, sel_k, move |k| {
                                Message::ImportRowKindSelected(rid, k)
                            }))
                            .width(Length::Fixed(140.0))
                            .into(),
                        );
                        acts.push(
                            container(choice_field("", c_opts, sel_c, move |c| {
                                Message::ImportRowCounterSelected(rid, c)
                            }))
                            .width(Length::Fixed(210.0))
                            .into(),
                        );
                        acts.push(action_btn(
                            "Registra nel ledger",
                            (!sel_c.is_empty()).then_some(Message::ImportRowPost(rid)),
                            true,
                            false,
                            true,
                            false,
                            false,
                        ));
                    }
                    if !resolved {
                        acts.push(action_btn(
                            "Ignora",
                            Some(Message::ImportRowIgnore(rid)),
                            false,
                            false,
                            true,
                            false,
                            false,
                        ));
                    }

                    data_row(
                        if r.description.is_empty() {
                            "—"
                        } else {
                            &r.description
                        },
                        format!("#{} · {}", r.row_number, r.transaction_date),
                        &r.review_state,
                        self.fmt_money(Some(r.amount_minor), &r.currency_code),
                        ThemeTokens::TEXT,
                        acts,
                    )
                },
            );

            rows_body = rows_body.push(rows_list);
            rows_body = rows_body.push(
                row![
                    action_btn(
                        "Precedenti",
                        (self.import_page_index > 0)
                            .then_some(Message::ImportOpenBatch(bid, self.import_page_index - 1)),
                        false,
                        false,
                        true,
                        false,
                        false
                    ),
                    text(format!("Pagina {}", self.import_page_index + 1))
                        .size(13)
                        .color(ThemeTokens::MUTED),
                    action_btn(
                        "Successive",
                        self.import_has_next
                            .then_some(Message::ImportOpenBatch(bid, self.import_page_index + 1)),
                        false,
                        false,
                        true,
                        false,
                        false
                    ),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            );
        } else {
            rows_body = rows_body.push(note("Seleziona un import."));
        }

        column![
            row![
                container(left_top).width(Length::FillPortion(1)),
                container(right_top).width(Length::FillPortion(1)),
            ]
            .spacing(GAP)
            .width(Length::Fill),
            card("", "Righe da riconciliare", false, rows_body),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    fn view_tools_fx(&self) -> Element<'_, Message> {
        let can_save = !self.fx_currency.is_empty();
        let left = card(
            "",
            "Nuovo tasso FX storico",
            false,
            column![
                choice_field(
                    "Valuta",
                    &self.opt_currencies_foreign,
                    &self.fx_currency,
                    Message::FxCurrencySelected
                ),
                input_field("Data", &self.fx_date, "AAAA-MM-GG", Message::FxDateChanged),
                input_field(
                    "1 unità vale, in valuta base",
                    &self.fx_rate,
                    "0,92",
                    Message::FxRateChanged
                ),
                action_btn(
                    "Salva tasso",
                    can_save.then_some(Message::FxSubmit),
                    true,
                    false,
                    false,
                    false,
                    false
                ),
            ]
            .spacing(10),
        );

        let r_items: Vec<Element<'_, Message>> = self
            .fx_rates
            .iter()
            .map(|r| {
                data_row(
                    &r.currency_code,
                    "",
                    &r.rate_date,
                    r.rate.normalize().to_string(),
                    ThemeTokens::TEXT,
                    Vec::new(),
                )
            })
            .collect();

        let right = card(
            "",
            "Tassi salvati",
            false,
            column![
                note("I tassi storici valorizzano conti e movimenti in valuta estera nella valuta base del book. Se manca un tasso, il reporting viene segnalato come incompleto invece di inventare un cambio."),
                bounded_list(460.0, "Nessun tasso salvato.", r_items),
            ]
            .spacing(10),
        );

        row![
            container(left).width(Length::FillPortion(1)),
            container(right).width(Length::FillPortion(1)),
        ]
        .spacing(GAP)
        .width(Length::Fill)
        .into()
    }

    // ---- OVERLAYS: Toast & Modal ----
    fn view_toast<'a>(&'a self, msg: &'a str, bad: bool) -> Element<'a, Message> {
        let bar_color = if bad { DANGER } else { ThemeTokens::ACCENT };
        let txt_color = if bad { DANGER } else { ThemeTokens::TEXT };
        let bar = container(
            Space::new()
                .width(Length::Fixed(4.0))
                .height(Length::Fixed(24.0)),
        )
        .style(move |_| container::Style {
            background: Some(Background::Color(bar_color)),
            border: Border {
                radius: 2.0.into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let inner = row![bar, text(msg).size(13).color(txt_color)]
            .spacing(12)
            .align_y(Alignment::Center)
            .padding(Padding::from([12.0, 14.0]));
        let box_el = neu_raised_soft(inner)
            .radius(ThemeTokens::CONTROL_RADIUS)
            .selected(!bad)
            .focused(!bad)
            .opaque_plate(true)
            .width(Length::Fixed(420.0));

        container(box_el)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Top)
            .padding(Padding {
                top: 24.0,
                right: 28.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    }

    fn view_modal<'a>(&'a self, modal: &'a ModalState) -> Element<'a, Message> {
        let (title, body): (&str, Element<'a, Message>) = match modal {
            ModalState::PromptRename { value, .. } => (
                "Rinomina",
                input_field("Nuovo nome", value, "", Message::ModalInputChanged),
            ),
            ModalState::PromptReversalDate { value, .. } => (
                "Storna",
                input_field(
                    "Data dello storno (AAAA-MM-GG, successiva all'inizio del monitoraggio)",
                    value,
                    "AAAA-MM-GG",
                    Message::ModalInputChanged,
                ),
            ),
            ModalState::ConfirmReversal { .. } => (
                "Conferma",
                text("Stornare questa transazione? Verrà registrata una transazione uguale e contraria alla stessa data; l'originale resta nello storico.")
                    .size(14)
                    .color(ThemeTokens::MUTED)
                    .into(),
            ),
            ModalState::ConfirmManagedRestore { name } => (
                "Conferma",
                text(format!(
                    "Ripristinare {name}? Lo stato corrente verrà salvato automaticamente prima del ripristino."
                ))
                .size(14)
                .color(ThemeTokens::MUTED)
                .into(),
            ),
            ModalState::ConfirmExternalRestore => (
                "Conferma",
                text("Ripristinare un backup sostituirà lo stato corrente. Verrà creato automaticamente un backup di sicurezza. Continuare?")
                    .size(14)
                    .color(ThemeTokens::MUTED)
                    .into(),
            ),
        };

        let dlg_content = column![
            text(title)
                .size(18)
                .font(FONT_BOLD)
                .color(ThemeTokens::TEXT),
            body,
            row![
                Space::new().width(Length::Fill),
                action_btn(
                    "Annulla",
                    Some(Message::ModalCancel),
                    false,
                    false,
                    false,
                    false,
                    false
                ),
                action_btn(
                    "OK",
                    Some(Message::ModalAccept),
                    true,
                    false,
                    false,
                    false,
                    false
                ),
            ]
            .spacing(10),
        ]
        .spacing(16);

        let dlg = neu_raised_strong(dlg_content)
            .radius(ThemeTokens::CARD_RADIUS)
            .padding(Padding::new(CARD_PAD + 4.0))
            .opaque_plate(true)
            .width(Length::Fixed(480.0));

        container(dlg)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.58))),
                shadow: Shadow::default(),
                ..Default::default()
            })
            .into()
    }
}

fn missing_fx_card<'a>(title: &'a str, items: &'a [MissingFx]) -> Element<'a, Message> {
    let summary = items
        .iter()
        .map(|m| format!("{} · {}", m.currency, m.date))
        .collect::<Vec<_>>()
        .join(" · ");
    card(
        "",
        "",
        true,
        column![
            text(title)
                .size(14)
                .font(FONT_BOLD)
                .color(ThemeTokens::ACCENT),
            note(summary),
        ]
        .spacing(6),
    )
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}
