use crate::review_state::ReviewState;
use crate::tui::app::{App, InputMode, View};
use crate::tui::theme::{score_intensity, ScoreTiers, ThemeColors};
use chrono::{Datelike, Local};
use ratatui::layout::Margin;
use ratatui::prelude::*;
use ratatui::widgets::{
    Block, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState, Table,
    Tabs,
};

/// Tag naming the reason a reviewed PR is back in the Active list.
fn wake_tag(state: &ReviewState) -> Option<&'static str> {
    match state {
        ReviewState::Pushed => Some("(updated)"),
        ReviewState::Mentioned => Some("(mentioned)"),
        ReviewState::ReviewRequested => Some("(re-requested)"),
        ReviewState::Stalled => Some("(stalled)"),
        ReviewState::NotReviewed | ReviewState::AwaitingAuthor => None,
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();

    // Handle very small terminal sizes gracefully
    if area.height < 6 || area.width < 30 {
        let msg = Paragraph::new("Terminal too small").alignment(Alignment::Center);
        frame.render_widget(msg, area);
        return;
    }

    // Layout: Title(1) + Tabs(1) + Table(fill) + Status(1)
    let chunks = Layout::vertical([
        Constraint::Length(1), // Title bar
        Constraint::Length(1), // Tab bar
        Constraint::Fill(1),   // PR table
        Constraint::Length(1), // Status bar
    ])
    .split(area);

    render_title(frame, chunks[0], app);
    render_tabs(frame, chunks[1], app);
    render_table(frame, chunks[2], app);
    render_status_bar(frame, chunks[3], app);

    // Render overlays based on input mode
    match app.input_mode {
        InputMode::SnoozeInput => render_snooze_popup(frame, app),
        InputMode::Help => render_help_popup(frame, app),
        InputMode::ScoreBreakdown => render_score_breakdown_popup(frame, app),
        InputMode::Normal => {}
    }

    // Render loading overlay if loading (appears on top of everything)
    if app.is_loading {
        render_loading_overlay(frame, app);
    }
}

fn render_title(frame: &mut Frame, area: Rect, app: &App) {
    // Build title with rate limit on the right
    let mut spans = vec![Span::styled(
        "PR Pal",
        Style::default().fg(app.theme_colors.title_color).bold(),
    )];

    // Add rate limit info on the right if available
    if let Some(remaining) = app.rate_limit_remaining {
        let rate_limit_text = format!("API: {} remaining", remaining);
        let left_len = "PR Pal".len();
        let right_len = rate_limit_text.len();
        let padding_len = (area.width as usize).saturating_sub(left_len + right_len);

        // Add padding and rate limit text
        spans.push(Span::raw(" ".repeat(padding_len)));
        spans.push(Span::styled(
            rate_limit_text,
            Style::default().fg(app.theme_colors.muted),
        ));
    }

    let title = Line::from(spans);
    frame.render_widget(Paragraph::new(title), area);
}

fn render_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let titles = vec!["Active", "Snoozed", "Ignored"];
    let selected = match app.current_view {
        View::Active => 0,
        View::Snoozed => 1,
        View::Ignored => 2,
    };

    let tabs = Tabs::new(titles)
        .select(selected)
        .style(Style::default().fg(app.theme_colors.muted))
        .highlight_style(
            Style::default()
                .fg(app.theme_colors.title_color)
                .bold()
                .reversed(),
        )
        .divider(" | ")
        .padding("  ", "  ");

    frame.render_widget(tabs, area);
}

fn render_table(frame: &mut Frame, area: Rect, app: &mut App) {
    let prs = app.current_prs();

    if prs.is_empty() {
        let empty_msg = Paragraph::new("No PRs to review")
            .alignment(Alignment::Center)
            .block(Block::default());
        frame.render_widget(empty_msg, area);
        return;
    }

    // Bars scale against the max of the full pool (active + snoozed) and
    // colors tier against its distribution, so both read the same across
    // views and don't jump when a row is snoozed.
    let pool = app.score_pool();
    let max_score = pool
        .iter()
        .copied()
        .filter(|s| s.is_finite())
        .fold(0.0_f64, f64::max);
    let tiers = ScoreTiers::from_scores(&pool);

    // Store PR count and selected position for scrollbar (before borrowing table_state)
    let pr_count = prs.len();
    let selected_pos = app.table_state.selected().unwrap_or(0);

    // Build rows, widths, and header based on current view
    let (rows, widths, header_cells): (Vec<Row>, Vec<Constraint>, Vec<&str>) = match app
        .current_view
    {
        View::Ignored => {
            // Ignored view: a chronological record, so no score column;
            // rows are oldest ignore first.
            let rows: Vec<Row> = prs
                .iter()
                .enumerate()
                .map(|(idx, (pr, _))| {
                    let index = format!("{}.", idx + 1);
                    let age = app
                        .ignore_state
                        .ignored_entries()
                        .get(&pr.url)
                        .map(|entry| entry.format_age())
                        .unwrap_or_else(|| "unknown".to_string());
                    let row_style = if idx % 2 == 1 {
                        Style::default().bg(app.theme_colors.row_alt_bg)
                    } else {
                        Style::default()
                    };

                    Row::new(vec![
                        Cell::from(index).style(Style::default().fg(app.theme_colors.index_color)),
                        Cell::from(pr.title.clone()),
                        Cell::from(age).style(Style::default().fg(app.theme_colors.muted)),
                        Cell::from(pr.short_ref()),
                    ])
                    .style(row_style)
                })
                .collect();

            let widths = vec![
                Constraint::Length(4),  // Index
                Constraint::Fill(1),    // Title
                Constraint::Length(12), // Ignored: "3mo ago"
                Constraint::Length(40), // PR ref
            ];

            (rows, widths, vec!["#", "Title", "Ignored", "PR"])
        }
        View::Snoozed => {
            // Snoozed view: 5 columns with Duration
            let rows: Vec<Row> = prs
                .iter()
                .enumerate()
                .map(|(idx, (pr, score_result))| {
                    let index = format!("{}.", idx + 1);
                    let score_str = format_score(score_result.score, score_result.incomplete);
                    let bar_line =
                        score_bar(score_result.score, max_score, 8, &app.theme_colors, &tiers);

                    // Build score cell with colored text and bar
                    let score_color = app.theme_colors.tier_color(score_result.score, &tiers);
                    let mut score_spans = vec![Span::styled(
                        format!("{:>5} ", score_str),
                        Style::default().fg(score_color),
                    )];
                    score_spans.extend(bar_line.spans);
                    let score_line = Line::from(score_spans);

                    let title = pr.title.clone();

                    // Duration: manual snoozes show remaining time; suppressed
                    // PRs are awaiting the author
                    let duration = if app.suppressed_urls.contains(&pr.url) {
                        "awaiting author".to_string()
                    } else {
                        app.snooze_state
                            .snoozed_entries()
                            .get(&pr.url)
                            .map(|entry| entry.format_remaining())
                            .unwrap_or_else(|| "unknown".to_string())
                    };

                    // Alternating row background (odd rows get subtle background)
                    let row_style = if idx % 2 == 1 {
                        Style::default().bg(app.theme_colors.row_alt_bg)
                    } else {
                        Style::default()
                    };

                    Row::new(vec![
                        Cell::from(index).style(Style::default().fg(app.theme_colors.index_color)),
                        Cell::from(score_line),
                        Cell::from(title),
                        Cell::from(duration).style(Style::default().fg(app.theme_colors.muted)),
                        Cell::from(pr.short_ref()),
                    ])
                    .style(row_style)
                })
                .collect();

            let widths = vec![
                Constraint::Length(4),  // Index
                Constraint::Length(16), // Score + bar
                Constraint::Fill(1),    // Title
                Constraint::Length(16), // Duration: "awaiting author" = 15 chars + padding
                Constraint::Length(40), // PR ref
            ];

            let header = vec!["#", "Score", "Title", "Duration", "PR"];

            (rows, widths, header)
        }
        View::Active => {
            // Active view: 4 columns without Duration
            let rows: Vec<Row> = prs
                .iter()
                .enumerate()
                .map(|(idx, (pr, score_result))| {
                    let index = format!("{}.", idx + 1);
                    let score_str = format_score(score_result.score, score_result.incomplete);
                    let bar_line =
                        score_bar(score_result.score, max_score, 8, &app.theme_colors, &tiers);

                    // Build score cell with colored text and bar
                    let score_color = app.theme_colors.tier_color(score_result.score, &tiers);
                    let mut score_spans = vec![Span::styled(
                        format!("{:>5} ", score_str),
                        Style::default().fg(score_color),
                    )];
                    score_spans.extend(bar_line.spans);
                    let score_line = Line::from(score_spans);

                    let title = pr.title.clone();

                    // Tag resurfaced PRs with the wake reason
                    let title_cell = match app.review_states.get(&pr.url).and_then(wake_tag) {
                        Some(tag) => Cell::from(Line::from(vec![
                            Span::styled(
                                format!("{} ", tag),
                                Style::default().fg(app.theme_colors.flash_success).bold(),
                            ),
                            Span::raw(title),
                        ])),
                        None => Cell::from(title),
                    };

                    // Alternating row background (odd rows get subtle background)
                    let row_style = if idx % 2 == 1 {
                        Style::default().bg(app.theme_colors.row_alt_bg)
                    } else {
                        Style::default()
                    };

                    Row::new(vec![
                        Cell::from(index).style(Style::default().fg(app.theme_colors.index_color)),
                        Cell::from(score_line),
                        title_cell,
                        Cell::from(pr.short_ref()),
                    ])
                    .style(row_style)
                })
                .collect();

            let widths = vec![
                Constraint::Length(4),  // Index: "99."
                Constraint::Length(16), // Score + bar: "12.3k ████░░░░"
                Constraint::Fill(1),    // Title
                Constraint::Length(40), // PR: "owner/repo-name#12345"
            ];

            let header = vec!["#", "Score", "Title", "PR"];

            (rows, widths, header)
        }
    };

    let table = Table::new(rows, widths)
        .header(
            Row::new(header_cells)
                .style(app.theme_colors.header_style)
                .bottom_margin(1),
        )
        .row_highlight_style(app.theme_colors.row_selected);

    frame.render_stateful_widget(table, area, &mut app.table_state);

    // Data rows on screen: area minus header row and its bottom margin.
    // Page and viewport jump keys move by this amount.
    let visible_rows = area.height.saturating_sub(2) as usize;
    app.visible_rows = visible_rows;

    // Render scrollbar if PR list exceeds visible area
    if pr_count > visible_rows {
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .thumb_style(Style::default().fg(app.theme_colors.scrollbar_thumb))
            .track_style(Style::default().fg(app.theme_colors.scrollbar_track));

        let mut scrollbar_state = ScrollbarState::new(pr_count).position(selected_pos);

        frame.render_stateful_widget(scrollbar, area, &mut scrollbar_state);
    }
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &App) {
    let text = if let Some((ref msg, _)) = app.flash_message {
        // Show flash message with color based on message type
        let msg_color =
            if msg.starts_with("Failed") || msg.starts_with("Error") || msg.contains("cancelled") {
                app.theme_colors.flash_error
            } else if msg.starts_with("Snoozed:")
                || msg.starts_with("Unsnoozed:")
                || msg.starts_with("Re-snoozed:")
                || msg.starts_with("Ignored:")
                || msg.starts_with("Unignored:")
                || msg.starts_with("Undid")
                || msg.starts_with("Refreshed")
                || msg.starts_with("Opened:")
            {
                app.theme_colors.flash_success
            } else {
                Color::Reset // Default for unknown message types
            };
        Line::from(Span::styled(msg.clone(), Style::default().fg(msg_color)))
    } else {
        // Show normal status
        let prs = app.current_prs();
        let count = format!("{} PRs", prs.len());

        let view_mode = match app.current_view {
            View::Active => "Active",
            View::Snoozed => "Snoozed",
            View::Ignored => "Ignored",
        };

        let elapsed = app.last_refresh.elapsed();
        let refresh_time = if elapsed.as_secs() < 60 {
            format!("refreshed {}s ago", elapsed.as_secs())
        } else {
            format!("refreshed {}m ago", elapsed.as_secs() / 60)
        };

        // Build hints with colored shortcut keys
        let mut hint_spans = Vec::new();
        let hints = match app.current_view {
            View::Active => vec![
                ("j", "/", "k", ":nav "),
                ("Enter", "", "", ":open "),
                ("b", "", "", ":breakdown "),
                ("s", "", "", ":snooze "),
                ("i", "", "", ":ignore "),
                ("r", "", "", ":refresh "),
                ("Tab", "", "", ":snoozed "),
                ("?", "", "", ":help "),
                ("q", "", "", ":quit"),
            ],
            View::Snoozed => vec![
                ("j", "/", "k", ":nav "),
                ("Enter", "", "", ":open "),
                ("b", "", "", ":breakdown "),
                ("s", "", "", ":resnooze "),
                ("i", "", "", ":ignore "),
                ("u", "", "", ":unsnooze "),
                ("r", "", "", ":refresh "),
                ("Tab", "", "", ":ignored "),
                ("?", "", "", ":help "),
                ("q", "", "", ":quit"),
            ],
            View::Ignored => vec![
                ("j", "/", "k", ":nav "),
                ("Enter", "", "", ":open "),
                ("s", "", "", ":snooze "),
                ("u", "", "", ":restore "),
                ("r", "", "", ":refresh "),
                ("Tab", "", "", ":active "),
                ("?", "", "", ":help "),
                ("q", "", "", ":quit"),
            ],
        };

        for (i, (key1, sep, key2, label)) in hints.iter().enumerate() {
            if i > 0 {
                hint_spans.push(Span::raw(" "));
            }
            hint_spans.push(Span::styled(
                *key1,
                Style::default().fg(app.theme_colors.status_key_color),
            ));
            if !sep.is_empty() {
                hint_spans.push(Span::raw(*sep));
                hint_spans.push(Span::styled(
                    *key2,
                    Style::default().fg(app.theme_colors.status_key_color),
                ));
            }
            hint_spans.push(Span::raw(*label));
        }

        let mut spans = vec![
            Span::styled(count, Style::default().fg(app.theme_colors.muted)),
            Span::raw(" "),
            Span::styled(view_mode, Style::default().fg(app.theme_colors.muted)),
            Span::raw(" "),
            Span::styled(refresh_time, Style::default().fg(app.theme_colors.muted)),
            Span::raw("  "),
        ];
        spans.extend(hint_spans);
        Line::from(spans)
    };

    frame.render_widget(
        Paragraph::new(text).style(Style::default().bg(app.theme_colors.status_bar_bg)),
        area,
    );
}

fn format_score(score: f64, incomplete: bool) -> String {
    let formatted = if score >= 1_000_000.0 {
        format!("{:.1}M", score / 1_000_000.0)
    } else if score >= 1_000.0 {
        format!("{:.1}k", score / 1_000.0)
    } else {
        format!("{:.0}", score)
    };

    // Trim trailing .0
    let trimmed = formatted.replace(".0M", "M").replace(".0k", "k");

    if incomplete {
        format!("{}*", trimmed)
    } else {
        trimmed
    }
}

fn score_bar(
    score: f64,
    max_score: f64,
    width: usize,
    theme_colors: &ThemeColors,
    tiers: &ScoreTiers,
) -> Line<'static> {
    let ratio = score_intensity(score, max_score);
    let filled = (ratio * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);

    // Get color based on score
    let bar_color = theme_colors.tier_color(score, tiers);

    let mut spans = Vec::new();
    if filled > 0 {
        spans.push(Span::styled(
            "█".repeat(filled),
            Style::default().fg(bar_color),
        ));
    }
    if empty > 0 {
        spans.push(Span::styled(
            "░".repeat(empty),
            Style::default().fg(theme_colors.bar_empty),
        ));
    }

    Line::from(spans)
}

/// Render the snooze duration input popup
fn render_snooze_popup(frame: &mut Frame, app: &App) {
    let popup_area = centered_rect_fixed(40, 7, frame.area());

    // Clear the background
    frame.render_widget(Clear, popup_area);

    // Render the popup border with accent color
    let block = Block::bordered()
        .title("Snooze Duration")
        .border_style(Style::default().fg(app.theme_colors.popup_border))
        .title_style(app.theme_colors.popup_title)
        .style(Style::default().bg(app.theme_colors.popup_bg));
    frame.render_widget(block.clone(), popup_area);

    // Get inner area (inside the border)
    let inner = block.inner(popup_area);

    // Split inner area for input, duration preview, end time, and help text
    let chunks = Layout::vertical([
        Constraint::Length(1), // Input line
        Constraint::Length(1), // Duration preview
        Constraint::Length(1), // End time preview
        Constraint::Length(1), // Help text (Enter/Esc)
    ])
    .split(inner);

    // Render input with cursor (cursor in cyan for visibility)
    let input_line = Line::from(vec![
        Span::raw(&app.snooze_input),
        Span::styled("|", Style::default().fg(Color::Cyan)),
    ]);
    let input = Paragraph::new(input_line);
    frame.render_widget(input, chunks[0]);

    // Render live duration preview. Empty is not an error yet, just a
    // prompt: a snooze needs a wake time (permanent hiding is `i`).
    let parse_result = if app.snooze_input.trim().is_empty() {
        None
    } else {
        Some(humantime::parse_duration(app.snooze_input.trim()))
    };

    let preview_text = match &parse_result {
        None => "e.g. 2h, 3d, 1w (i to ignore)".to_string(),
        Some(Ok(d)) => humantime::format_duration(*d).to_string(),
        Some(Err(_)) => "invalid duration".to_string(),
    };

    let preview_color = match &parse_result {
        None => app.theme_colors.muted,
        Some(Ok(_)) => Color::Green,
        Some(Err(_)) => Color::Red,
    };

    let preview = Paragraph::new(Line::from(vec![
        Span::styled("Duration: ", Style::default().fg(app.theme_colors.muted)),
        Span::styled(preview_text, Style::default().fg(preview_color)),
    ]));
    frame.render_widget(preview, chunks[1]);

    // Render end time preview
    let end_time_text = match &parse_result {
        None => String::new(),
        Some(Ok(d)) => {
            let now = Local::now();
            let end = now + chrono::Duration::from_std(*d).unwrap_or_default();
            let days_away = (end.date_naive() - now.date_naive()).num_days();
            let time = end.format("%H:%M");
            // Days until end of current ISO week (Mon=1..Sun=7)
            // e.g. Tuesday(2): days_to_week_end = 7 - 2 = 5 (Wed,Thu,Fri,Sat,Sun)
            let days_to_week_end = 7 - now.weekday().number_from_monday() as i64;
            let date_part = if days_away == 0 {
                "today".to_string()
            } else if days_away == 1 {
                "tomorrow".to_string()
            } else if days_away <= days_to_week_end {
                format!("this {}", end.format("%A"))
            } else if days_away <= days_to_week_end + 7 {
                format!("next {}", end.format("%A"))
            } else if end.year() == now.year() {
                end.format("%b %-d").to_string()
            } else {
                end.format("%b %-d, %Y").to_string()
            };
            format!("Ends: {} {}", date_part, time)
        }
        Some(Err(_)) => String::new(),
    };
    let end_time = Paragraph::new(end_time_text).style(Style::default().fg(app.theme_colors.muted));
    frame.render_widget(end_time, chunks[2]);

    // Render help text
    let help = Paragraph::new("Enter: confirm | Esc: cancel")
        .style(Style::default().fg(app.theme_colors.muted));
    frame.render_widget(help, chunks[3]);
}

/// Create a centered rectangle with fixed width and height
fn centered_rect_fixed(width: u16, height: u16, area: Rect) -> Rect {
    // Clamp dimensions to area bounds
    let width = width.min(area.width);
    let height = height.min(area.height);

    // Calculate centered position
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;

    Rect {
        x,
        y,
        width,
        height,
    }
}

/// Render the help overlay popup
fn render_help_popup(frame: &mut Frame, app: &App) {
    let popup_area = centered_rect_fixed(50, 20, frame.area());

    // Clear the background
    frame.render_widget(Clear, popup_area);

    // Render the popup border with accent color
    let block = Block::bordered()
        .title(" Keyboard Shortcuts ")
        .border_style(Style::default().fg(app.theme_colors.popup_border))
        .title_style(app.theme_colors.popup_title)
        .style(Style::default().bg(app.theme_colors.popup_bg));
    frame.render_widget(block.clone(), popup_area);

    // Get inner area (inside the border)
    let inner = block.inner(popup_area);

    // Build help text with two-column layout using programmatic padding
    let help_entries: Vec<(&str, &str)> = vec![
        ("j / Down", "Move down"),
        ("k / Up", "Move up"),
        ("PgDn / PgUp", "Page down / up"),
        ("g / G", "First / last row"),
        ("H / M / L", "Top / middle / bottom of view"),
        ("Enter / o", "Open PR in browser"),
        ("b", "Score breakdown"),
        ("s", "Snooze / re-snooze PR"),
        ("i", "Ignore PR (hide for good)"),
        ("u", "Unsnooze / unignore PR"),
        ("z", "Undo last action"),
        ("Tab / Shift-Tab", "Next / previous view"),
        ("r", "Refresh PRs (bypasses cache)"),
        ("?", "Show/hide this help"),
        ("q / Ctrl-c", "Quit"),
    ];

    let max_key_width = help_entries.iter().map(|(k, _)| k.len()).max().unwrap_or(0);

    let mut help_lines: Vec<Line> = help_entries
        .iter()
        .map(|(key, description)| {
            Line::from(vec![
                Span::styled(
                    format!("{:<width$}", key, width = max_key_width + 4),
                    Style::default()
                        .fg(app.theme_colors.status_key_color)
                        .bold(),
                ),
                Span::raw(*description),
            ])
        })
        .collect();

    help_lines.push(Line::from(""));
    help_lines.push(Line::from(Span::styled(
        "Press any key to close",
        Style::default().fg(app.theme_colors.muted),
    )));

    let help_text = Paragraph::new(help_lines);
    frame.render_widget(help_text, inner);
}

/// Render the loading spinner overlay
fn render_loading_overlay(frame: &mut Frame, app: &App) {
    let popup_area = centered_rect_fixed(30, 3, frame.area());

    // Clear the background
    frame.render_widget(Clear, popup_area);

    // Render the popup border with accent color
    let block = Block::bordered()
        .border_style(Style::default().fg(app.theme_colors.popup_border))
        .style(Style::default().bg(app.theme_colors.popup_bg));
    frame.render_widget(block.clone(), popup_area);

    // Get inner area (inside the border)
    let inner = block.inner(popup_area);

    // Braille spinner animation
    let spinner_chars = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    let spinner = spinner_chars[app.spinner_frame % 10];

    // Display different text based on whether this is initial load or refresh
    let text =
        if app.active_prs.is_empty() && app.snoozed_prs.is_empty() && app.ignored_prs.is_empty() {
            format!("{} Loading PRs...", spinner)
        } else {
            format!("{} Refreshing...", spinner)
        };

    let loading_text = Paragraph::new(text)
        .alignment(Alignment::Center)
        .style(Style::default().fg(app.theme_colors.title_color));

    frame.render_widget(loading_text, inner);
}

/// Render the score breakdown detail popup
fn render_score_breakdown_popup(frame: &mut Frame, app: &App) {
    // Get selected PR and score result
    let (pr, score_result) = match app.selected_pr().zip(app.selected_score_result()) {
        Some(pair) => pair,
        None => return, // Defensive: shouldn't happen but exit gracefully
    };

    let breakdown = &score_result.breakdown;

    // Calculate dynamic height: 4 header lines + 2 lines per factor + 3 footer lines
    // Each factor uses 2 lines: values + indented description
    let num_factors = breakdown.factors.len();
    let factor_lines = if num_factors == 0 { 2 } else { num_factors * 2 };
    let content_height = 4 + factor_lines + 3;
    let popup_height = (content_height as u16).min(frame.area().height.saturating_sub(2));

    let popup_area = centered_rect_fixed(57, popup_height + 2, frame.area());

    // Clear the background
    frame.render_widget(Clear, popup_area);

    // Render the popup border with accent color
    let block = Block::bordered()
        .title(" Score Breakdown ")
        .border_style(Style::default().fg(app.theme_colors.popup_border))
        .title_style(app.theme_colors.popup_title)
        .style(Style::default().bg(app.theme_colors.popup_bg));
    frame.render_widget(block.clone(), popup_area);

    // Get inner area (inside the border)
    let inner = block.inner(popup_area);
    let inner = inner.inner(Margin {
        horizontal: 1,
        vertical: 1,
    });

    // Build content lines
    let mut lines = Vec::new();

    // Line 1: PR reference in muted text
    lines.push(Line::from(Span::styled(
        pr.short_ref(),
        Style::default().fg(app.theme_colors.muted),
    )));

    // Line 2: PR title (truncate if needed)
    let max_title_width = (inner.width as usize).saturating_sub(2);
    let title = if pr.title.len() > max_title_width {
        format!("{}...", &pr.title[..max_title_width.saturating_sub(3)])
    } else {
        pr.title.clone()
    };
    lines.push(Line::from(title));

    // Line 3: Empty separator
    lines.push(Line::from(""));

    // Line 4: Base score
    lines.push(Line::from(vec![
        Span::raw("Base score:  "),
        Span::styled(
            format!("{:.1}", breakdown.base_score),
            Style::default().bold(),
        ),
    ]));

    // Lines 5+: Factor contributions
    if breakdown.factors.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "No scoring factors configured",
            Style::default().fg(app.theme_colors.muted),
        )));
    } else {
        for factor in &breakdown.factors {
            // Determine color for after value based on change
            let after_color = if factor.after > factor.before {
                Color::Green
            } else if factor.after < factor.before {
                Color::Red
            } else {
                Color::Reset
            };

            // Line 1: label + before -> after
            lines.push(Line::from(vec![
                Span::styled(
                    format!("{}: ", factor.label),
                    Style::default().fg(app.theme_colors.title_color).bold(),
                ),
                Span::styled(
                    format!("{:.1}", factor.before),
                    Style::default().fg(app.theme_colors.muted),
                ),
                Span::raw(" -> "),
                Span::styled(
                    format!("{:.1}", factor.after),
                    Style::default().fg(after_color).bold(),
                ),
            ]));

            // Line 2: indented description
            lines.push(Line::from(Span::styled(
                format!("  {}", factor.description),
                Style::default().fg(app.theme_colors.muted),
            )));
        }
    }

    // Line N-2: Empty separator
    lines.push(Line::from(""));

    // Line N-1: Final score with color
    let tiers = ScoreTiers::from_scores(&app.score_pool());
    let score_color = app.theme_colors.tier_color(score_result.score, &tiers);

    lines.push(Line::from(vec![
        Span::raw("Final score: "),
        Span::styled(
            format!("{:.1}", score_result.score),
            Style::default().fg(score_color).bold(),
        ),
    ]));

    // Line N: Help text
    lines.push(Line::from(Span::styled(
        "Esc or d to close",
        Style::default().fg(app.theme_colors.muted),
    )));

    let paragraph = Paragraph::new(lines);
    frame.render_widget(paragraph, inner);
}

// LOCKED: regression for since-my-review review workflow (feat/since-my-review).
// All tests in this module are locked. Wake-reason tags shown on resurfaced Active rows.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_state::ReviewState;

    #[test]
    fn wake_tags_name_the_reason_a_pr_resurfaced() {
        assert_eq!(wake_tag(&ReviewState::Pushed), Some("(updated)"));
        assert_eq!(wake_tag(&ReviewState::Mentioned), Some("(mentioned)"));
        assert_eq!(
            wake_tag(&ReviewState::ReviewRequested),
            Some("(re-requested)")
        );
        assert_eq!(wake_tag(&ReviewState::Stalled), Some("(stalled)"));
    }

    #[test]
    fn no_wake_tag_for_quiet_states() {
        assert_eq!(wake_tag(&ReviewState::NotReviewed), None);
        assert_eq!(wake_tag(&ReviewState::AwaitingAuthor), None);
    }

    // LOCKED: regression for score gradient collapse under outliers (feat/log-score-gradient).
    // Bar fill follows log intensity, not linear share of the max.
    #[test]
    fn score_bar_fills_by_log_intensity() {
        let colors = ThemeColors::dark();
        let max = 191_200.0;
        let tiers = ScoreTiers::from_scores(&[max, 62_600.0, 191.2]);
        let fill = |score: f64| -> usize {
            score_bar(score, max, 8, &colors, &tiers)
                .spans
                .iter()
                .flat_map(|span| span.content.chars())
                .filter(|c| *c == '█')
                .count()
        };
        assert_eq!(fill(max), 8);
        // ~3x below the max: near-tied, 7 of 8 (linear math showed 3 of 8).
        assert_eq!(fill(62_600.0), 7);
        // Three decades below the max: empty.
        assert_eq!(fill(191.2), 0);
    }

    #[test]
    fn format_score_uses_plain_integer_below_one_thousand() {
        assert_eq!(format_score(0.0, false), "0");
        assert_eq!(format_score(42.0, false), "42");
        assert_eq!(format_score(999.0, false), "999");
    }

    #[test]
    fn format_score_uses_k_suffix_and_trims_trailing_zero() {
        assert_eq!(format_score(1_000.0, false), "1k");
        assert_eq!(format_score(1_500.0, false), "1.5k");
        // 999_999 rounds to "1000.0" at one decimal, which the trailing-zero trim
        // then collapses to "1000k" (not "1000.0k").
        assert_eq!(format_score(999_999.0, false), "1000k");
    }

    #[test]
    fn format_score_uses_m_suffix_and_trims_trailing_zero() {
        assert_eq!(format_score(1_000_000.0, false), "1M");
        assert_eq!(format_score(2_500_000.0, false), "2.5M");
    }

    #[test]
    fn format_score_appends_marker_for_incomplete_scores() {
        assert_eq!(format_score(42.0, true), "42*");
        assert_eq!(format_score(1_500.0, true), "1.5k*");
    }

    #[test]
    fn centered_rect_fixed_centers_within_a_larger_area() {
        let area = Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 50,
        };
        let rect = centered_rect_fixed(40, 7, area);
        assert_eq!(rect.width, 40);
        assert_eq!(rect.height, 7);
        assert_eq!(rect.x, 30);
        assert_eq!(rect.y, 21);
    }

    #[test]
    fn centered_rect_fixed_clamps_to_area_bounds_when_requested_size_is_larger() {
        let area = Rect {
            x: 5,
            y: 5,
            width: 20,
            height: 10,
        };
        let rect = centered_rect_fixed(100, 100, area);
        assert_eq!(rect.width, 20);
        assert_eq!(rect.height, 10);
        assert_eq!(rect.x, 5);
        assert_eq!(rect.y, 5);
    }
}
