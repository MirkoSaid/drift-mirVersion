use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, Wrap};
use ratatui::Frame;

use crate::app::{App, Level, LyricsState, MenuAction, Mode, PlayState, SearchKind, View, NO_KEY};
use crate::lyrics::Lyrics;
use crate::model::{fmt_time, Track};
use crate::radio::{Focus as RadioFocus, Tab as RadioTab};
use ratatui_image::{Resize, StatefulImage};

/* The three ways lyrics get drawn: the side panel, centered fullscreen, and
the left-aligned column next to the cover art. */
#[derive(Clone, Copy, PartialEq, Eq)]
enum LyricsLayout {
    Panel,
    Full,
    Cover,
}

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn gradient(_t: f64, accent: Color) -> Color {
    accent
}

/* Cursor row: accent-colored bold text plus a bar, no filled background. */
const CURSOR: &str = "▎";
const LYRIC_HIGHLIGHT_BG: Color = Color::Rgb(30, 30, 30);

fn selected_style(accent: Color) -> Style {
    Style::new().fg(accent).add_modifier(Modifier::BOLD)
}

/* Swap the leading space of a menu line for the cursor bar. */
fn cursor_text(text: &str) -> String {
    match text.strip_prefix(' ') {
        Some(rest) => format!("{CURSOR}{rest}"),
        None => text.to_string(),
    }
}

fn header_style() -> Style {
    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let artwork_mode = app.mode == Mode::LyricsArtwork;
    let body;

    if app.mode == Mode::Radio {
        let [top, content, playing] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(4),
        ])
        .areas(area);
        body = content;
        draw_radio_header(f, app, top);
        draw_radio(f, app, content);
        draw_now_playing(f, app, playing);
    } else if app.mode.is_lyrics() {
        let [top, content, playing] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(4),
        ])
        .areas(area);
        body = content;
        draw_lyrics_header(f, app, top);
        let (vis, rest) =
            split_visualizer(app, content, true).unwrap_or((Rect::default(), content));
        if artwork_mode {
            draw_lyrics_artwork(f, app, rest);
        } else {
            draw_lyrics(f, app, rest, LyricsLayout::Full);
        }
        if !vis.is_empty() {
            draw_visualizer(f, app, vis);
        }
        if !artwork_mode {
            draw_now_playing(f, app, playing);
        }
    } else {
        let [top, content, playing] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(4),
        ])
        .areas(area);
        body = content;

        // The queue box sits on the left. The song list keeps the rest of
        // the window, with its section tabs directly above it.
        let show_queue = app.queue_sidebar && !app.lyrics_panel && content.width >= 96;
        let (queue, list_area) = if show_queue {
            let panel = content.width.saturating_sub(76).clamp(32, 40);
            let [queue, list] =
                Layout::horizontal([Constraint::Length(panel), Constraint::Min(40)]).areas(content);
            (Some(queue), list)
        } else {
            (None, content)
        };

        // The brand keeps the top-left corner; the tabs start exactly where
        // the song list starts, above it.
        let header_left = queue.map_or(10, |queue| queue.width);
        let [brand, tabs] =
            Layout::horizontal([Constraint::Length(header_left), Constraint::Min(0)]).areas(top);
        draw_brand(f, app, brand);
        draw_tabs(f, app, tabs);

        let list = if app.lyrics_panel && list_area.width >= 70 {
            let [list, side] =
                Layout::horizontal([Constraint::Min(40), Constraint::Percentage(40)])
                    .areas(list_area);
            draw_lyrics(f, app, side, LyricsLayout::Panel);
            list
        } else {
            list_area
        };

        let browser = app.view == View::Playlists && !app.in_playlist();
        let (vis, list_draw) =
            split_visualizer(app, list, !browser).unwrap_or((Rect::default(), list));
        match app.view {
            View::Results => draw_tracks(f, app, list_draw, View::Results),
            View::Queue if queue.is_some() => draw_tracks(f, app, list_draw, View::Queue),
            View::Queue => draw_queue(f, app, list_draw),
            View::Playlists => draw_playlists(f, app, list_draw),
            View::RecentlyPlayed => draw_history(f, app, list_draw, false),
            View::MostPlayed => draw_history(f, app, list_draw, true),
        }
        if !vis.is_empty() {
            draw_visualizer(f, app, vis);
        }
        if let Some(queue) = queue {
            // The queue keeps the top of the column and the cover gets its own
            // block below it, split at the same line as the song list and the
            // visualizer on the right.
            match queue_and_cover(queue) {
                Some((up_next, cover)) => {
                    draw_queue_panel(f, app, up_next);
                    draw_cover_panel(f, app, cover);
                }
                None => draw_queue_panel(f, app, queue),
            }
        }
        draw_now_playing(f, app, playing);
    }
    if app.mode == Mode::Command {
        draw_palette(f, app, area);
    }
    if app.mode == Mode::ConfirmDelete {
        draw_confirm(f, app, area);
    }
    if app.mode == Mode::Menu {
        draw_menu(f, app, area);
    }
    if app.mode == Mode::Help {
        draw_help(f, app, area);
    }
    if app.mode == Mode::ArtistPick {
        draw_artist_picker(f, app, area);
    }
    if app.mode == Mode::CollectionPick {
        draw_collection_picker(f, app, area);
    }
    if app.mode == Mode::Info {
        draw_info(f, app, area);
    }
    if !artwork_mode {
        draw_toast(f, app, body);
    }
}

fn hints(items: &[(&str, &str)], width: u16) -> Option<Line<'static>> {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    let mut len = 2usize;
    for (i, (key, label)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", dim()));
            len += 2;
        }
        spans.push(Span::styled(
            key.to_string(),
            Style::new().fg(Color::Yellow),
        ));
        spans.push(Span::styled(format!(" {label}"), dim()));
        len += key.chars().count() + 1 + label.chars().count();
    }
    spans.push(Span::raw(" "));
    (len + 4 <= width as usize).then(|| Line::from(spans).right_aligned())
}

fn draw_brand(f: &mut Frame, app: &App, area: Rect) {
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" ♪ ", Style::new().fg(app.accent)),
            Span::styled("Drift", Style::new().fg(app.accent).bold()),
        ]))
        .alignment(Alignment::Center),
        area,
    );
}

fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let activity = match (&app.busy, &app.download_status) {
        (Some(busy), Some(download)) => Some(format!("{busy} · {download}")),
        (busy, download) => busy.as_ref().or(download.as_ref()).cloned(),
    };
    let activity_width = activity
        .as_ref()
        .map_or(0, |b| b.chars().count() as u16 + 4);
    let tabs_width = area.width.saturating_sub(activity_width) as usize;

    let full = [
        ("Results", app.results.len()),
        ("Queue", app.queue.len()),
        ("Playlists", app.store.playlists.len()),
        ("Recently Played", app.history_data.entries.len()),
        ("Most Played", app.history_data.entries.len()),
    ];
    let short = [
        ("Results", app.results.len()),
        ("Queue", app.queue.len()),
        ("Playlists", app.store.playlists.len()),
        ("Recent", app.history_data.entries.len()),
        ("Most", app.history_data.entries.len()),
    ];

    let active = Style::new()
        .fg(app.accent)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let build = |titles: &[(&str, usize)], counts: bool| -> Option<Vec<Span<'static>>> {
        let mut spans: Vec<Span> = Vec::new();
        let mut len = 0usize;
        for (i, (title, count)) in titles.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
                len += 2;
            }
            if i == app.view.idx() {
                let text = if counts {
                    format!("{title} {count}")
                } else {
                    (*title).to_string()
                };
                len += text.chars().count();
                spans.push(Span::styled(text, active));
            } else {
                len += title.chars().count();
                spans.push(Span::styled(
                    (*title).to_string(),
                    Style::new().fg(Color::Gray),
                ));
                if counts {
                    let count = format!(" {count}");
                    len += count.chars().count();
                    spans.push(Span::styled(count, dim()));
                }
            }
        }
        (len <= tabs_width).then_some(spans)
    };

    let spans = build(&full, true)
        .or_else(|| build(&full, false))
        .or_else(|| build(&short, true))
        .or_else(|| build(&short, false))
        .unwrap_or_default();

    let [tabs, right] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(activity_width)]).areas(area);
    f.render_widget(Paragraph::new(Line::from(spans)), tabs);

    if let Some(busy) = &activity {
        let spin = SPINNER[app.tick % SPINNER.len()];
        f.render_widget(
            Paragraph::new(format!("{spin} {busy}… "))
                .alignment(Alignment::Right)
                .style(Style::new().fg(Color::Yellow)),
            right,
        );
    }
}

fn draw_radio_header(f: &mut Frame, app: &App, area: Rect) {
    let loading = app.radio_browser.countries_loading
        || app.radio_browser.tags_loading
        || app.radio_browser.stations_loading;
    let mut spans = vec![
        Span::styled(" ♪ ", Style::new().fg(app.accent)),
        Span::styled("Drift", Style::new().fg(app.accent).bold()),
        Span::styled(" · World Radio", Style::new().fg(app.accent).bold()),
    ];
    if loading {
        spans.push(Span::styled(
            format!("  {}", SPINNER[app.tick % SPINNER.len()]),
            Style::new().fg(Color::Yellow),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_radio(f: &mut Frame, app: &mut App, area: Rect) {
    let sidebar = (area.width / 3).clamp(22, 36);
    let [side, main] =
        Layout::horizontal([Constraint::Length(sidebar), Constraint::Min(16)]).areas(area);
    let (vis, stations) = split_visualizer(app, main, true).unwrap_or((Rect::default(), main));
    draw_radio_sidebar(f, app, side);
    draw_radio_stations(f, app, stations);
    if !vis.is_empty() {
        draw_visualizer(f, app, vis);
    }
}

fn draw_radio_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.radio_browser.focus == RadioFocus::Sidebar;
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(" Radio ")
        .border_style(Style::new().fg(if focused { app.accent } else { Color::DarkGray }));
    if let Some(h) = hints(
        &[("Enter", "browse"), ("Tab", "stations"), ("r", "reload")],
        area.width,
    ) {
        block = block.title_bottom(h);
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.is_empty() {
        return;
    }

    let [tabs, list] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let active = Style::new()
        .fg(app.accent)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let (countries, tags) = match app.radio_browser.tab {
        RadioTab::Countries => (active, dim()),
        RadioTab::Tags => (dim(), active),
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" 1 ", Style::new().fg(Color::Yellow)),
            Span::styled("Countries", countries),
            Span::raw("  "),
            Span::styled(" 2 ", Style::new().fg(Color::Yellow)),
            Span::styled("Genres", tags),
        ])),
        tabs,
    );
    if list.is_empty() {
        return;
    }

    let wide = area.width >= 32;
    match app.radio_browser.tab {
        RadioTab::Countries => {
            if app.radio_browser.countries.is_empty() {
                let message = if app.radio_browser.countries_loading {
                    "Loading countries…"
                } else {
                    "No countries yet — press r"
                };
                return empty_hint(f, Block::default(), list, &[message]);
            }
            let rows: Vec<Row<'static>> = app
                .radio_browser
                .countries
                .iter()
                .map(|country| {
                    let count = country.station_count.to_string();
                    if wide {
                        Row::new(vec![
                            Cell::from(country.region.clone()).style(dim()),
                            Cell::from(country.name.clone()),
                            Cell::from(count).style(dim()),
                        ])
                    } else {
                        Row::new(vec![
                            Cell::from(format!("{} · {}", country.region, country.name)),
                            Cell::from(count).style(dim()),
                        ])
                    }
                })
                .collect();
            let widths = if wide {
                vec![
                    Constraint::Length(8),
                    Constraint::Fill(1),
                    Constraint::Length(6),
                ]
            } else {
                vec![Constraint::Fill(1), Constraint::Length(6)]
            };
            let table = Table::new(rows, widths)
                .row_highlight_style(selected_style(app.accent))
                .highlight_symbol(CURSOR);
            f.render_stateful_widget(table, list, &mut app.radio_browser.country_state);
        }
        RadioTab::Tags => {
            if app.radio_browser.tags.is_empty() {
                let message = if app.radio_browser.tags_loading {
                    "Loading genres…"
                } else {
                    "No genres yet — press r"
                };
                return empty_hint(f, Block::default(), list, &[message]);
            }
            let rows: Vec<Row<'static>> = app
                .radio_browser
                .tags
                .iter()
                .map(|tag| {
                    Row::new(vec![
                        Cell::from(tag.name.clone()),
                        Cell::from(tag.station_count.to_string()).style(dim()),
                    ])
                })
                .collect();
            let table = Table::new(rows, [Constraint::Fill(1), Constraint::Length(6)])
                .row_highlight_style(selected_style(app.accent))
                .highlight_symbol(CURSOR);
            f.render_stateful_widget(table, list, &mut app.radio_browser.tag_state);
        }
    }
}

fn draw_radio_stations(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.radio_browser.focus == RadioFocus::Stations;
    let label = app.radio_browser.filter.label();
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(Line::from(vec![
            Span::styled(" Stations ", Style::new().fg(app.accent).bold()),
            Span::styled("· ", dim()),
            Span::styled(label, Style::new().fg(Color::White)),
        ]))
        .border_style(Style::new().fg(if focused { app.accent } else { Color::DarkGray }));
    let hint = if app.radio_browser.searching {
        &[("Enter", "search"), ("Esc", "cancel")][..]
    } else if focused {
        &[
            ("Enter", "play"),
            ("a", "queue"),
            ("/", "search"),
            ("s", "sort"),
            ("r", "refresh"),
            ("Esc", "close"),
        ][..]
    } else {
        &[
            ("Enter", "browse"),
            ("1 2", "browse by"),
            ("Tab", "stations"),
            ("r", "reload"),
            ("Esc", "close"),
        ][..]
    };
    if let Some(h) = hints(hint, area.width) {
        block = block.title_bottom(h);
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    let (search, list) = if app.radio_browser.searching {
        let [search, list] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
        (Some(search), list)
    } else {
        (None, inner)
    };
    if let Some(search) = search {
        let mut spans = vec![Span::styled(" / ", Style::new().fg(app.accent).bold())];
        if app.radio_browser.search_buf.is_empty() {
            spans.push(Span::styled("search stations…", dim()));
        } else {
            spans.push(Span::styled(
                app.radio_browser.search_buf.clone(),
                Style::new().fg(Color::White),
            ));
        }
        spans.push(Span::styled("█", Style::new().fg(app.accent)));
        f.render_widget(Paragraph::new(Line::from(spans)), search);
    }
    if list.is_empty() {
        return;
    }
    if app.radio_browser.stations.is_empty() {
        let message = if app.radio_browser.stations_loading {
            "Asking the radio directory…"
        } else {
            "Pick a country or genre, or press / to search"
        };
        return empty_hint(f, Block::default(), list, &[message]);
    }

    let playing = app
        .now_track()
        .filter(|_| app.play_state != PlayState::Stopped)
        .map(|track| track.id.clone());
    let wide = area.width >= 88;
    let mid = area.width >= 60;
    let rows: Vec<Row<'static>> = app
        .radio_browser
        .stations
        .iter()
        .enumerate()
        .map(|(i, station)| {
            let marker = match playing.as_deref() {
                Some(id) if id == station.url => match app.play_state {
                    PlayState::Paused => "⏸",
                    PlayState::Loading => "…",
                    _ => "▶",
                },
                _ => " ",
            };
            let mut cells = vec![Cell::from(marker)];
            if wide {
                cells.push(Cell::from(format!("{:>3}", i + 1)).style(dim()));
            }
            cells.push(Cell::from(station.name.clone()));
            if wide || mid {
                let country = if station.country.is_empty() {
                    "—".into()
                } else {
                    station.country.clone()
                };
                cells.push(Cell::from(country).style(dim()));
            }
            if wide {
                let tags = if station.tags.is_empty() {
                    "—".into()
                } else {
                    station
                        .tags
                        .split(',')
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                cells.push(Cell::from(tags).style(dim()));
            }
            let bitrate = if station.bitrate > 0 {
                format!("{}k", station.bitrate)
            } else {
                "—".into()
            };
            cells.push(Cell::from(bitrate).style(dim()));
            let row = Row::new(cells);
            if playing.as_deref() == Some(station.url.as_str()) {
                row.style(Style::new().fg(Color::Green).add_modifier(Modifier::BOLD))
            } else {
                row
            }
        })
        .collect();
    let mut widths = vec![Constraint::Length(2)];
    let mut header = vec![""];
    if wide {
        widths.push(Constraint::Length(4));
        header.push("#");
    }
    widths.push(Constraint::Fill(3));
    header.push("Station");
    if wide || mid {
        widths.push(Constraint::Fill(2));
        header.push("Country");
    }
    if wide {
        widths.push(Constraint::Fill(2));
        header.push("Tags");
    }
    widths.push(Constraint::Length(7));
    header.push("kbps");

    let mut table = Table::new(rows, widths)
        .column_spacing(1)
        .row_highlight_style(selected_style(app.accent))
        .highlight_symbol(CURSOR);
    if list.height >= 4 {
        table = table.header(Row::new(header).style(header_style()));
    }
    f.render_stateful_widget(table, list, &mut app.radio_browser.station_state);
}

fn playing_marker(app: &App) -> Option<(String, &'static str)> {
    let id = app
        .now_track()
        .filter(|_| app.play_state != PlayState::Stopped)?
        .id
        .clone();
    let marker = match app.play_state {
        PlayState::Paused => "⏸",
        PlayState::Loading => "…",
        _ => "▶",
    };
    Some((id, marker))
}

fn track_rows<'a>(
    tracks: &'a [Track],
    playing: Option<(&str, &'a str)>,
    show_album: bool,
) -> Vec<Row<'a>> {
    tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let is_playing = playing.is_some_and(|(id, _)| id == t.id);
            let marker = if is_playing {
                playing.map_or("", |p| p.1)
            } else {
                ""
            };
            let mut cells = vec![
                Cell::from(marker),
                Cell::from(format!("{:>3}", i + 1)).style(dim()),
                Cell::from(t.title.as_str()),
                Cell::from(t.artist.as_str()),
            ];
            if show_album {
                cells.push(Cell::from(t.album.as_deref().unwrap_or("")));
            }
            cells.push(
                Cell::from(t.duration.map_or(String::new(), |d| fmt_time(d as f64))).style(dim()),
            );
            let row = Row::new(cells);
            if is_playing {
                row.style(Style::new().fg(Color::Green).add_modifier(Modifier::BOLD))
            } else {
                row
            }
        })
        .collect()
}

fn track_table<'a>(
    rows: Vec<Row<'a>>,
    show_album: bool,
    block: Block<'a>,
    accent: Color,
) -> Table<'a> {
    let mut header = vec!["", "  #", "Title", "Artist"];
    let mut widths = vec![
        Constraint::Length(2),
        Constraint::Length(4),
        Constraint::Fill(3),
        Constraint::Fill(2),
    ];
    if show_album {
        header.push("Album");
        widths.push(Constraint::Fill(2));
    }
    header.push("Time");
    widths.push(Constraint::Length(7));

    Table::new(rows, widths)
        .header(Row::new(header).style(header_style()))
        .block(block)
        .column_spacing(1)
        .row_highlight_style(selected_style(accent))
        .highlight_symbol(CURSOR)
}

fn empty_hint(f: &mut Frame, block: Block, area: Rect, lines: &[&str]) {
    let text: Vec<Line> = lines.iter().map(|l| Line::from(*l).style(dim())).collect();
    f.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .block(block),
        area,
    );
}

fn draw_tracks(f: &mut Frame, app: &mut App, area: Rect, view: View) {
    let show_album = area.width >= 76 && view == View::Results;
    let now = playing_marker(app);
    let playing = now.as_ref().map(|(id, marker)| (id.as_str(), *marker));

    let (tracks, title) = match view {
        View::Queue => (&app.queue, " Queue ".to_string()),
        _ => (&app.results, format!(" {} ", app.results_title)),
    };
    let mut block = Block::bordered()
        .title(format!("{title}({}) ", tracks.len()))
        .border_style(Style::new().fg(app.accent));
    if !tracks.is_empty() {
        let keys: &[(&str, &str)] = if view == View::Queue {
            &[
                ("⏎", "play"),
                ("x", "remove"),
                ("J/K", "move"),
                ("G", "menu"),
                ("?", "help"),
            ]
        } else {
            &[
                ("⏎", "play"),
                ("a", "queue"),
                ("G", "menu"),
                ("/", "search"),
                ("?", "help"),
            ]
        };
        if let Some(h) = hints(keys, area.width) {
            block = block.title_bottom(h);
        }
    }

    if tracks.is_empty() {
        let hint: &[&str] = if view == View::Queue {
            &[
                "",
                "The queue is empty.",
                "Press `a` on a search result to queue it.",
            ]
        } else {
            &[
                "",
                "No results yet.",
                "Press / and type a query, or use  :search \"daft punk\"",
            ]
        };
        return empty_hint(f, block, area, hint);
    }
    let rows = track_rows(tracks, playing, show_album);
    let table = track_table(rows, show_album, block, app.accent);
    let idx = view.idx();
    f.render_stateful_widget(table, area, &mut app.states[idx]);
}

/* The Queue tab shows the current song first: title, artist and "Up next",
then its cover at the bottom. Very short windows fall back to the
plain track table so there is still room for the list. */
fn draw_queue(f: &mut Frame, app: &mut App, area: Rect) {
    let art_h = queue_art_height(area);
    if art_h == 0 {
        return draw_tracks(f, app, area, View::Queue);
    }

    let mut block = Block::bordered()
        .title(format!(" Queue ({}) ", app.queue.len()))
        .border_style(Style::new().fg(app.accent));
    if !app.queue.is_empty() {
        let keys: &[(&str, &str)] = &[
            ("⏎", "play"),
            ("x", "remove"),
            ("J/K", "move"),
            ("G", "menu"),
            ("?", "help"),
        ];
        if let Some(h) = hints(keys, area.width) {
            block = block.title_bottom(h);
        }
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 7 || inner.width < 8 {
        return;
    }

    let [title_row, artist_row, _, _, up_next_label, up_next, art] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(art_h),
    ])
    .areas(inner);

    draw_queue_now_playing(f, app, title_row, artist_row, art);
    f.render_widget(
        Paragraph::new(Line::styled(" Up next", header_style())),
        up_next_label,
    );
    draw_up_next(f, app, up_next);
}

/* Size of the cover inside the queue box. It keeps a square shape and
leaves at least a few rows for "Up next" above it. 0 means "no cover". */
fn queue_art_height(area: Rect) -> u16 {
    let inner_h = area.height.saturating_sub(2);
    let inner_w = area.width.saturating_sub(2);
    let art = inner_h
        .saturating_sub(9)
        .min(inner_w.saturating_sub(4) / 2)
        .min(16);
    if art < 4 {
        0
    } else {
        art
    }
}

fn draw_queue_now_playing(
    f: &mut Frame,
    app: &mut App,
    title_row: Rect,
    artist_row: Rect,
    art: Rect,
) {
    let Some(track) = app.now_track().cloned() else {
        f.render_widget(
            Paragraph::new("Nothing playing")
                .alignment(Alignment::Center)
                .style(Style::new().fg(Color::Gray).bold()),
            title_row,
        );
        f.render_widget(
            Paragraph::new("Press / to search, then ⏎ to play")
                .alignment(Alignment::Center)
                .style(dim()),
            artist_row,
        );
        return;
    };

    let active = app.play_state != PlayState::Stopped;
    f.render_widget(
        Paragraph::new(truncate_cells(&track.title, title_row.width as usize))
            .alignment(Alignment::Center)
            .style(if active {
                Style::new().fg(Color::White).bold()
            } else {
                Style::new().fg(Color::Gray).bold()
            }),
        title_row,
    );

    let by_line = track_byline(&track);
    f.render_widget(
        Paragraph::new(truncate_cells(&by_line, artist_row.width as usize))
            .alignment(Alignment::Center)
            .style(dim()),
        artist_row,
    );

    draw_cover_art(f, app, &track.id, art, art);
}

/* Artist names plus the album, the same line the queue box shows. */
fn track_byline(track: &Track) -> String {
    let mut line = track.artist_names().join(", ");
    if let Some(album) = track.album.as_deref().filter(|a| !a.is_empty()) {
        line.push_str(" — ");
        line.push_str(album);
    }
    line
}

/* Queue rows above the cover. The current song keeps its ▶ marker because
the table mirrors the whole queue, not only the rows after it. */
fn draw_up_next(f: &mut Frame, app: &mut App, area: Rect) {
    if area.width < 10 || area.height == 0 {
        return;
    }
    if app.queue.is_empty() {
        f.render_widget(
            Paragraph::new(vec![
                Line::styled("No queued tracks.", dim()),
                Line::styled("Press / to search, then a to queue songs.", dim()),
            ])
            .alignment(Alignment::Center),
            area,
        );
        return;
    }

    let now = playing_marker(app);
    let playing = now.as_ref().map(|(id, marker)| (id.as_str(), *marker));
    let rows = track_rows(&app.queue, playing, false);
    let table = track_table(rows, false, Block::default(), app.accent);
    f.render_stateful_widget(table, area, &mut app.states[View::Queue.idx()]);
}

fn clipped(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width <= 1 {
        return "…".chars().take(width).collect();
    }
    text.chars().take(width - 1).collect::<String>() + "…"
}

fn draw_queue_panel(f: &mut Frame, app: &mut App, area: Rect) {
    // No bottom border: the cover block right below opens with that line, so
    // the two boxes share one divider instead of drawing two of them.
    let mut block = Block::bordered()
        .borders(Borders::TOP | Borders::LEFT | Borders::RIGHT)
        .title(format!(" Queue ({}) ", app.queue.len()))
        .border_style(Style::new().fg(app.accent));
    if let Some(h) = hints(&[("gq", "full queue")], area.width) {
        block = block.title_top(h.alignment(Alignment::Right));
    }

    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height < 2 {
        return;
    }

    let current = app.now_track().cloned();
    let text_width = inner.width.saturating_sub(1) as usize;
    let [label, list] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    f.render_widget(
        Paragraph::new(Line::styled(" Up next", header_style())),
        label,
    );
    f.render_widget(
        Paragraph::new(queue_up_next_lines(app, current.as_ref(), text_width))
            .wrap(Wrap { trim: true }),
        list,
    );
}

/* Split the queue column so the cover block starts exactly on the song list's
bottom border, the same line where the visualizer starts on the right. */
fn queue_and_cover(area: Rect) -> Option<(Rect, Rect)> {
    if area.height < 6 {
        return None;
    }
    let band = (area.height / 2).clamp(2, 16);
    let cover_h = (band + 1).min(area.height.saturating_sub(1));
    let [up_next, cover] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(cover_h)]).areas(area);
    Some((up_next, cover))
}

/* The current cover in its own block under the queue. The art keeps its
square shape and is centred, using every row the block can spare. */
fn draw_cover_panel(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::bordered().border_style(Style::new().fg(app.accent));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    match app.now_track().cloned() {
        Some(track) => draw_cover_art(f, app, &track.id, inner, inner),
        None => {
            let [_, line, _] = Layout::vertical([
                Constraint::Min(1),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .areas(inner);
            f.render_widget(
                Paragraph::new("Nothing playing")
                    .alignment(Alignment::Center)
                    .style(dim()),
                line,
            );
        }
    }
}

fn queue_up_next_lines(
    app: &App,
    current: Option<&Track>,
    text_width: usize,
) -> Vec<Line<'static>> {
    let current_queue_index = app.current.filter(|&i| {
        app.queue
            .get(i)
            .zip(current)
            .is_some_and(|(queued, now)| queued.id == now.id)
    });
    let upcoming = app
        .queue
        .iter()
        .enumerate()
        .filter(|(i, _)| current_queue_index.is_none_or(|current| *i > current));

    let mut lines = Vec::new();
    for (i, track) in upcoming {
        lines.push(Line::from(vec![
            Span::styled(format!(" {:>2} ", i + 1), dim()),
            Span::styled(
                clipped(&track.title, text_width.saturating_sub(5)),
                Style::new().fg(Color::Gray),
            ),
        ]));
    }
    if lines.is_empty() {
        lines.push(Line::styled(" No queued tracks", dim()));
    }
    lines
}

fn draw_history(f: &mut Frame, app: &mut App, area: Rect, most_played: bool) {
    let entries = app.history_data.sorted(most_played);
    let title = if most_played {
        " Most Played "
    } else {
        " Recently Played "
    };
    let mut block = Block::bordered()
        .title(format!("{title}({}) ", entries.len()))
        .border_style(Style::new().fg(app.accent));
    if !entries.is_empty() {
        if let Some(h) = hints(
            &[("⏎", "play"), ("a", "queue"), ("G", "menu"), ("?", "help")],
            area.width,
        ) {
            block = block.title_bottom(h);
        }
    }
    if entries.is_empty() {
        return empty_hint(
            f,
            block,
            area,
            &[
                "",
                "No listening history yet.",
                "Play a song to start building it.",
            ],
        );
    }

    let show_album = area.width >= 88;
    let now = playing_marker(app);
    let playing = now.as_ref().map(|(id, marker)| (id.as_str(), *marker));
    let mut rows = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let track = &entry.track;
        let is_playing = playing.is_some_and(|(id, _)| id == track.id);
        let marker = if is_playing {
            playing.map_or("", |p| p.1)
        } else {
            ""
        };
        let mut cells = vec![
            Cell::from(marker),
            Cell::from(format!("{:>3}", i + 1)).style(dim()),
            Cell::from(track.title.as_str()),
            Cell::from(track.artist.as_str()),
        ];
        if show_album {
            cells.push(Cell::from(track.album.as_deref().unwrap_or("")));
        }
        cells.push(
            Cell::from(track.duration.map_or(String::new(), |d| fmt_time(d as f64))).style(dim()),
        );
        cells.push(Cell::from(format!("{}", entry.play_count)).style(dim()));
        let row = Row::new(cells);
        rows.push(if is_playing {
            row.style(Style::new().fg(Color::Green).add_modifier(Modifier::BOLD))
        } else {
            row
        });
    }
    let mut header = vec!["", "  #", "Title", "Artist"];
    let mut widths = vec![
        Constraint::Length(2),
        Constraint::Length(4),
        Constraint::Fill(3),
        Constraint::Fill(2),
    ];
    if show_album {
        header.push("Album");
        widths.push(Constraint::Fill(2));
    }
    header.extend(["Time", "Plays"]);
    widths.extend([Constraint::Length(7), Constraint::Length(7)]);
    let table = Table::new(rows, widths)
        .header(Row::new(header).style(header_style()))
        .block(block)
        .column_spacing(1)
        .row_highlight_style(selected_style(app.accent))
        .highlight_symbol(CURSOR);
    f.render_stateful_widget(
        table,
        area,
        &mut app.states[if most_played {
            View::MostPlayed.idx()
        } else {
            View::RecentlyPlayed.idx()
        }],
    );
}

fn draw_open_playlist(f: &mut Frame, app: &mut App, area: Rect, name: &str) {
    let now = playing_marker(app);
    let playing = now.as_ref().map(|(id, marker)| (id.as_str(), *marker));

    let Some(tracks) = app.store.playlists.get(name) else {
        return;
    };
    let mut block = Block::bordered()
        .title(format!(" {name} ({}) ", tracks.len()))
        .border_style(Style::new().fg(app.accent));
    if !tracks.is_empty() {
        let keys = [
            ("⏎", "play"),
            ("a", "queue"),
            ("x", "remove"),
            ("G", "menu"),
            ("←", "back"),
        ];
        if let Some(h) = hints(&keys, area.width) {
            block = block.title_bottom(h);
        }
    }
    if tracks.is_empty() {
        return empty_hint(
            f,
            block,
            area,
            &[
                "",
                "This playlist is empty.",
                "Add songs with  :addto \"name\"  from Results or Queue.",
            ],
        );
    }
    let show_album = area.width >= 76;
    let rows = track_rows(tracks, playing, show_album);
    let table = track_table(rows, show_album, block, app.accent);
    f.render_stateful_widget(table, area, &mut app.pl_state);
}

fn draw_playlists(f: &mut Frame, app: &mut App, area: Rect) {
    if app.in_playlist() {
        if let Some(name) = app.open.clone() {
            return draw_open_playlist(f, app, area, &name);
        }
    }
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(35), Constraint::Percentage(65)]).areas(area);

    let mut block = Block::bordered()
        .title(format!(" Playlists ({}) ", app.store.playlists.len()))
        .border_style(Style::new().fg(app.accent));
    if !app.store.playlists.is_empty() {
        if let Some(h) = hints(&[("⏎", "load"), ("→", "open"), ("G", "menu")], left.width) {
            block = block.title_bottom(h);
        }
    }

    if app.store.playlists.is_empty() {
        empty_hint(
            f,
            block,
            left,
            &[
                "",
                "No playlists yet.",
                "Queue some songs, then",
                ":save \"name\"",
            ],
        );
        let b = Block::bordered().title(" Preview ").border_style(dim());
        f.render_widget(b, right);
        return;
    }

    let rows: Vec<Row> = app
        .store
        .playlists
        .iter()
        .enumerate()
        .map(|(i, (name, tracks))| {
            Row::new(vec![
                Cell::from(format!("{:>2}", i + 1)).style(dim()),
                Cell::from(name.as_str()),
                Cell::from(format!("{}", tracks.len())).style(dim()),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(3),
            Constraint::Fill(1),
            Constraint::Length(5),
        ],
    )
    .header(Row::new(vec!["", "Name", "Songs"]).style(header_style()))
    .block(block)
    .row_highlight_style(selected_style(app.accent))
    .highlight_symbol(CURSOR);
    f.render_stateful_widget(table, left, &mut app.states[View::Playlists.idx()]);

    let sel = app.selected();
    let preview_block = Block::bordered().title(" Preview ").border_style(dim());
    match app
        .playlist_name(sel)
        .and_then(|n| app.store.playlists.get(&n))
    {
        Some(tracks) if !tracks.is_empty() => {
            let show_album = right.width >= 70;
            let rows = track_rows(tracks, None, show_album);
            f.render_widget(
                track_table(rows, show_album, preview_block, app.accent),
                right,
            );
        }
        _ => f.render_widget(preview_block, right),
    }
}

/// Split `area` into the visualizer panel and what stays of the list below.
/// Callers pass whether the current screen has a navigable list panel: the
/// playlist browser shows a preview there instead, so it opts out.
fn split_visualizer(app: &App, area: Rect, allowed: bool) -> Option<(Rect, Rect)> {
    if !allowed || !app.visualizer.enabled || area.width < 8 || area.height < 6 {
        return None;
    }
    let height = (area.height / 2).clamp(2, 16);
    let [rest, vis] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(height)]).areas(area);
    Some((vis, rest))
}

fn draw_visualizer(f: &mut Frame, app: &mut App, area: Rect) {
    let mut block = Block::bordered()
        .title(format!(" Visualizer · {} ", app.visualizer.mode_name()))
        .border_style(Style::new().fg(app.accent));
    if let Some(h) = hints(&[("^V", "toggle"), ("V", "mode")], area.width) {
        block = block.title_bottom(h);
    }
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.is_empty() {
        return;
    }
    let lines = app
        .visualizer
        .render(inner.width as usize, inner.height as usize, app.accent);
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_now_playing(f: &mut Frame, app: &App, area: Rect) {
    let active = app.play_state != PlayState::Stopped;
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if active { app.accent } else { Color::DarkGray }))
        .title(Line::from(vec![
            Span::styled(" ♪ ", Style::new().fg(app.accent).bold()),
            Span::styled("Now Playing ", Style::new().fg(app.accent).bold()),
        ]));

    let mut pending = String::new();
    if let Some(c) = app.count {
        pending.push_str(&c.to_string());
    }
    for key in &app.pending {
        pending.push_str(&key.to_string());
    }
    if !pending.is_empty() {
        block = block.title_bottom(
            Line::styled(
                format!(" {pending} "),
                Style::new().fg(Color::Yellow).bold(),
            )
            .right_aligned(),
        );
    }

    let inner = block.inner(area);
    f.render_widget(block, area);
    let [l1, l2] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);

    let on = Style::new().fg(app.accent).bold();
    let vol_cells = 5usize;
    let vol_fill = ((app.volume as usize * vol_cells) + 50) / 100;
    let mut flags = vec![
        Span::styled("⇄", if app.shuffle { on } else { dim() }),
        Span::raw("  "),
        Span::styled(
            match app.repeat {
                crate::model::RepeatMode::Off => "↻".to_string(),
                m => format!("↻ {}", m.label()),
            },
            if app.repeat != crate::model::RepeatMode::Off {
                on
            } else {
                dim()
            },
        ),
        Span::raw("   "),
        Span::styled("vol ", dim()),
    ];
    for i in 0..vol_cells {
        flags.push(if i < vol_fill.min(vol_cells) {
            Span::styled(
                "━",
                Style::new().fg(gradient(i as f64 / vol_cells as f64, app.accent)),
            )
        } else {
            Span::styled("─", dim())
        });
    }
    flags.push(Span::styled(
        format!(" {:>3}%", app.volume),
        Style::new().fg(Color::Gray),
    ));
    flags.push(Span::raw(" "));
    let flags_w: usize = flags.iter().map(|s| s.content.chars().count()).sum();
    let [title_area, flags_area] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(flags_w as u16)]).areas(l1);
    f.render_widget(Paragraph::new(Line::from(flags)), flags_area);

    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    match app.play_state {
        PlayState::Loading => spans.push(Span::styled(
            format!("{}      ", SPINNER[app.tick % SPINNER.len()]),
            Style::new().fg(Color::Yellow),
        )),
        PlayState::Playing => spans.push(Span::raw("      ")),
        PlayState::Paused => {
            spans.push(Span::styled("⏸ ", Style::new().fg(Color::Yellow)));
            spans.push(Span::raw("     "));
        }
        _ => {}
    }
    spans.push(Span::raw(" "));
    match (app.now_track(), active) {
        (Some(t), true) => {
            spans.push(Span::styled(
                t.title.clone(),
                Style::new().fg(Color::White).bold(),
            ));
            spans.push(Span::styled("  ·  ", dim()));
            spans.push(Span::styled(t.artist.clone(), Style::new().fg(app.accent)));
        }
        (Some(t), false) => spans.push(Span::styled(
            format!("Last played: {} — {}", t.title, t.artist),
            dim(),
        )),
        _ => spans.push(Span::styled("Nothing playing  ·  press / to search", dim())),
    }
    f.render_widget(Paragraph::new(Line::from(spans)), title_area);

    let live = app.now_track().is_some_and(Track::is_stream);
    let left = if live {
        " LIVE ".to_string()
    } else {
        format!(" {} ", fmt_time(app.position))
    };
    let right = if live {
        String::new()
    } else {
        format!(
            " {} ",
            if app.duration > 0.0 {
                fmt_time(app.duration)
            } else {
                "--:--".into()
            }
        )
    };
    let bar_w = (l2.width as usize).saturating_sub(left.chars().count() + right.chars().count());
    let ratio = if app.duration > 0.0 {
        (app.position / app.duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let head = ((ratio * bar_w as f64) as usize).min(bar_w.saturating_sub(1));
    let mut line = vec![Span::styled(left, Style::new().fg(Color::Gray))];
    for i in 0..bar_w {
        line.push(if live {
            Span::styled(
                "━",
                Style::new().fg(gradient(i as f64 / bar_w.max(1) as f64, app.accent)),
            )
        } else if !active || app.duration <= 0.0 {
            Span::styled("─", dim())
        } else if i < head {
            Span::styled(
                "━",
                Style::new().fg(gradient(i as f64 / bar_w.max(1) as f64, app.accent)),
            )
        } else if i == head {
            Span::styled("●", Style::new().fg(Color::White).bold())
        } else {
            Span::styled("─", dim())
        });
    }
    line.push(Span::styled(right, Style::new().fg(Color::Gray)));
    f.render_widget(Paragraph::new(Line::from(line)), l2);
}

fn draw_lyrics_header(f: &mut Frame, app: &App, area: Rect) {
    let unsynced = matches!(&app.lyrics, LyricsState::Ready(l) if !l.synced);
    let mut title = vec![
        Span::styled(" Drift", Style::new().fg(app.accent).bold()),
        Span::styled(
            if app.mode == Mode::LyricsArtwork {
                "  ·  Lyrics / cover"
            } else {
                "  ·  Lyrics"
            },
            dim(),
        ),
    ];
    if unsynced {
        title.push(Span::styled("  ·  not synced", dim()));
    }
    f.render_widget(Paragraph::new(Line::from(title)), area);

    let mut keys = vec![
        ("space", "pause"),
        ("h l", "seek"),
        ("n N", "skip"),
        ("+ -", "volume"),
        ("s r", "shuffle/repeat"),
    ];
    if unsynced {
        keys.insert(0, ("j k", "scroll"));
    }
    keys.push((
        "F",
        if app.mode == Mode::LyricsArtwork {
            "close"
        } else {
            "cover view"
        },
    ));
    keys.push(("Esc", "close"));
    if let Some(h) = hints(&keys, area.width.saturating_sub(30)) {
        f.render_widget(Paragraph::new(h), area);
    }
}

fn draw_lyrics_artwork(f: &mut Frame, app: &mut App, area: Rect) {
    let [track, lyrics] =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
            .horizontal_margin(3)
            .spacing(4)
            .areas(area);
    draw_cover_track(f, app, track);
    draw_lyrics(f, app, lyrics, LyricsLayout::Cover);
}

/* Average color of one cell in a gw x gh grid laid over the image. */
fn sample_color(img: &image::RgbImage, gx: u32, gy: u32, gw: u32, gh: u32) -> Color {
    let (w, h) = img.dimensions();
    let x0 = (gx * w / gw).min(w - 1);
    let x1 = ((gx + 1) * w / gw).clamp(x0 + 1, w);
    let y0 = (gy * h / gh).min(h - 1);
    let y1 = ((gy + 1) * h / gh).clamp(y0 + 1, h);
    let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
    for y in y0..y1 {
        for x in x0..x1 {
            let [pr, pg, pb] = img.get_pixel(x, y).0;
            r += u32::from(pr);
            g += u32::from(pg);
            b += u32::from(pb);
            n += 1;
        }
    }
    let n = n.max(1);
    Color::Rgb((r / n) as u8, (g / n) as u8, (b / n) as u8)
}

/* Fallback for terminals with no image protocol. Every cell shows two
pixels stacked on top of each other (upper half block: fg is the top
one, bg is the bottom one). It's blocky, but you can still tell what the
cover is. */
fn draw_cover_blocks(f: &mut Frame, img: &image::RgbImage, area: Rect) {
    if area.is_empty() || img.width() == 0 || img.height() == 0 {
        return;
    }
    // cells are about twice as tall as wide, so square = 2 columns per row
    let cols = area.width.min(area.height.saturating_mul(2));
    let rows = cols / 2;
    if rows == 0 {
        return;
    }
    let x0 = area.x + (area.width - cols) / 2;
    let y0 = area.y + (area.height - rows) / 2;
    let (gw, gh) = (u32::from(cols), u32::from(rows) * 2);
    let buf = f.buffer_mut();
    for cy in 0..rows {
        for cx in 0..cols {
            let top = sample_color(img, u32::from(cx), u32::from(cy) * 2, gw, gh);
            let bottom = sample_color(img, u32::from(cx), u32::from(cy) * 2 + 1, gw, gh);
            buf[(x0 + cx, y0 + cy)]
                .set_symbol("▀")
                .set_fg(top)
                .set_bg(bottom);
        }
    }
}

/* Cut text down to `max` cells and add an ellipsis if anything got lost. */
fn truncate_cells(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    if max > 0 {
        out.push('…');
    }
    out
}

/* Thin progress bar with a little knob at the current spot. */
fn thin_bar(width: usize, ratio: f64, accent: Color) -> Line<'static> {
    let width = width.max(1);
    let ratio = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let head = ((ratio * width as f64) as usize).min(width - 1);
    let spans: Vec<Span<'static>> = (0..width)
        .map(|i| {
            if i < head {
                Span::styled("━", Style::new().fg(accent))
            } else if i == head {
                Span::styled("●", Style::new().fg(Color::White).bold())
            } else {
                Span::styled("─", dim())
            }
        })
        .collect();
    Line::from(spans)
}

/* Draws the cover into `art`. If there's nothing to show yet, prints a short
message across the whole `column` instead, so it doesn't wrap in the
narrow art box. */
fn draw_cover_art(f: &mut Frame, app: &mut App, track_id: &str, art: Rect, column: Rect) {
    // a cover only counts if it belongs to the song playing right now
    let fresh = app.cover_id.as_deref() == Some(track_id);
    if let Some(cover) = app.cover.as_mut().filter(|_| fresh) {
        if art.is_empty() {
            return;
        }
        let fit = cover.size_for(Resize::Fit(None), art);
        // the fitted image can be smaller than the box, so center it
        let image_area = Rect::new(
            art.x + art.width.saturating_sub(fit.width) / 2,
            art.y + art.height.saturating_sub(fit.height) / 2,
            fit.width.min(art.width),
            fit.height.min(art.height),
        );
        f.render_stateful_widget(StatefulImage::default(), image_area, cover);
        return;
    }
    if let Some(thumb) = app.cover_thumb.as_ref().filter(|_| fresh) {
        draw_cover_blocks(f, thumb, art);
        return;
    }
    if art.is_empty() {
        return;
    }
    let live = app
        .now_track()
        .is_some_and(|track| track.is_stream() && track.id == track_id);
    let message = if live {
        "Live radio"
    } else if app.cover_loading || !fresh {
        "Loading cover…"
    } else {
        "Cover art unavailable"
    };
    f.render_widget(
        Paragraph::new(message)
            .style(dim())
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        Rect::new(column.x, art.y, column.width, art.height),
    );
}

/* Title (with the star and menu glyphs on the right) and "artist — album". */
fn draw_track_text(f: &mut Frame, track: &Track, title_row: Rect, artist_row: Rect) {
    // skip the glyphs when there's barely any room
    let side = if title_row.width >= 16 { 6 } else { 0 };
    let [title_area, side_area] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(side)]).areas(title_row);
    f.render_widget(
        Paragraph::new(Line::styled(
            truncate_cells(&track.title, title_area.width as usize),
            Style::new().fg(Color::White).bold(),
        )),
        title_area,
    );
    if side > 0 {
        f.render_widget(
            Paragraph::new(Line::styled("☆  ···", Style::new().fg(Color::Gray)))
                .alignment(Alignment::Right),
            side_area,
        );
    }

    let mut by_line = track.artist_names().join(", ");
    if let Some(album) = track.album.as_deref().filter(|a| !a.is_empty()) {
        by_line.push_str(" — ");
        by_line.push_str(album);
    }
    f.render_widget(
        Paragraph::new(Line::styled(
            truncate_cells(&by_line, artist_row.width as usize),
            dim(),
        )),
        artist_row,
    );
}

/* Progress bar, with elapsed time on the left and time left on the right. */
fn draw_progress(f: &mut Frame, app: &App, track: &Track, bar_row: Rect, time_row: Rect) {
    // the player doesn't always know the length yet, fall back to the track's
    let duration = if app.duration.is_finite() && app.duration > 0.0 {
        app.duration
    } else {
        track.duration.map_or(0.0, f64::from)
    };
    let position = app.position.max(0.0);
    let ratio = if duration > 0.0 {
        (position / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    f.render_widget(
        Paragraph::new(thin_bar(bar_row.width as usize, ratio, app.accent)),
        bar_row,
    );

    let remaining = if duration > 0.0 {
        format!("-{}", fmt_time((duration - position).max(0.0)))
    } else {
        "--:--".to_string()
    };
    let [elapsed_area, _, remaining_area] = Layout::horizontal([
        Constraint::Length(8),
        Constraint::Min(0),
        Constraint::Length(8),
    ])
    .areas(time_row);
    f.render_widget(
        Paragraph::new(fmt_time(position)).style(dim()),
        elapsed_area,
    );
    f.render_widget(
        Paragraph::new(remaining)
            .style(dim())
            .alignment(Alignment::Right),
        remaining_area,
    );
}

/* Left column of the cover view. Everything is stacked and centered
vertically: cover, gap, title, artist, progress bar, times. */
fn draw_cover_track(f: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let Some(track) = app
        .now_track()
        .filter(|_| app.play_state != PlayState::Stopped)
        .cloned()
    else {
        f.render_widget(Paragraph::new("Nothing playing").style(dim()), area);
        return;
    };

    // gap under the cover + title + artist + progress + times
    const INFO_ROWS: u16 = 5;
    // Cells are about twice as tall as wide, so a square cover can't be
    // taller than width / 2. Take 3/4 of that so it doesn't hog the column,
    // and drop the cover completely when the terminal is really short.
    let max_art = area.height.saturating_sub(INFO_ROWS).min(area.width / 2);
    let art_h = if max_art >= 4 { max_art * 3 / 4 } else { 0 };
    let used = if art_h > 0 {
        art_h + INFO_ROWS
    } else {
        INFO_ROWS - 1
    };
    let total = used.min(area.height);
    // the text below lines up with the cover's edges
    let stack_w = if art_h > 0 {
        (art_h * 2).min(area.width)
    } else {
        area.width
    };
    let stack = Rect::new(
        area.x + (area.width - stack_w) / 2,
        area.y + (area.height - total) / 2,
        stack_w,
        total,
    );
    let gap = u16::from(art_h > 0);
    let [art, _, title_row, artist_row, bar_row, time_row] = Layout::vertical([
        Constraint::Length(art_h),
        Constraint::Length(gap),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(stack);

    draw_cover_art(f, app, &track.id, art, area);
    draw_track_text(f, &track, title_row, artist_row);
    draw_progress(f, app, &track, bar_row, time_row);
}

fn spotlight_style(color: Color, bg: Option<Color>) -> Style {
    let style = Style::new().fg(color).bold();
    bg.map_or(style, |bg| style.bg(bg))
}

fn lyric_rows(
    lyrics: &Lyrics,
    position: f64,
    width: usize,
    roomy: bool,
    fade: bool,
    accent: Color,
) -> (Vec<Line<'static>>, Option<usize>) {
    let active = lyrics.active(position);
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut focus = None;
    for (i, line) in lyrics.lines.iter().enumerate() {
        let is_active = active == Some(i);
        let bg = (is_active && roomy).then_some(LYRIC_HIGHLIGHT_BG);
        let wrap_width = if bg.is_some() {
            width.saturating_sub(4).max(1)
        } else {
            width
        };
        let parts = wrap_words(&line.text, wrap_width);
        if is_active {
            if roomy {
                rows.push(Line::raw(""));
            }
            focus = Some(rows.len() + parts.len().max(1) / 2);
        }
        if parts.is_empty() {
            if is_active {
                let mut spans = Vec::new();
                if let Some(bg) = bg {
                    spans.push(Span::styled("  ", Style::new().bg(bg)));
                }
                spans.push(Span::styled("♪", spotlight_style(accent, bg)));
                if let Some(bg) = bg {
                    spans.push(Span::styled("  ", Style::new().bg(bg)));
                }
                rows.push(Line::from(spans));
            } else {
                rows.push(Line::raw(""));
            }
            if roomy {
                rows.push(Line::raw(""));
                if is_active {
                    rows.push(Line::raw(""));
                }
            }
            continue;
        }
        if is_active {
            let total: usize = parts.iter().map(|p| p.chars().count()).sum();
            let mut fill = (lyrics.progress(i, position) * total as f64).round() as usize;
            for part in parts {
                let done = fill.min(part.chars().count());
                fill -= done;
                let sung: String = part.chars().take(done).collect();
                let rest: String = part.chars().skip(done).collect();
                let mut spans = Vec::new();
                if let Some(bg) = bg {
                    spans.push(Span::styled("  ", Style::new().bg(bg)));
                }
                spans.push(Span::styled(sung, spotlight_style(accent, bg)));
                spans.push(Span::styled(rest, spotlight_style(Color::White, bg)));
                if let Some(bg) = bg {
                    spans.push(Span::styled("  ", Style::new().bg(bg)));
                }
                rows.push(Line::from(spans));
            }
        } else {
            let ahead = active.map_or(i as isize + 1, |a| i as isize - a as isize);
            let style = if fade && lyrics.synced && active.is_some() {
                // closest lines stay readable, the rest fade out with distance
                match ahead.unsigned_abs() {
                    0..=1 => Style::new().fg(Color::Gray),
                    2 => Style::new().fg(Color::DarkGray),
                    _ => Style::new().fg(Color::DarkGray).add_modifier(Modifier::DIM),
                }
            } else {
                let color = match (lyrics.synced, ahead) {
                    (false, _) | (_, 1..=2) => Color::Gray,
                    _ => Color::DarkGray,
                };
                Style::new().fg(color)
            };
            rows.extend(parts.into_iter().map(|p| Line::styled(p, style)));
        }
        if roomy {
            rows.push(Line::raw(""));
            if is_active {
                rows.push(Line::raw(""));
            }
        }
    }
    (rows, focus)
}

fn draw_lyrics(f: &mut Frame, app: &mut App, area: Rect, layout: LyricsLayout) {
    let full = layout != LyricsLayout::Panel;
    let inner = if layout == LyricsLayout::Cover {
        area
    } else if full {
        let w = area.width.saturating_sub(4).min(76);
        Rect {
            x: area.x + (area.width - w) / 2,
            width: w,
            ..area
        }
    } else {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(dim())
            .title(Span::styled(
                " ♪ Lyrics ",
                Style::new().fg(app.accent).bold(),
            ));
        let inner = block.inner(area);
        f.render_widget(block, area);
        inner.inner(Margin::new(1, 0))
    };
    if inner.width < 4 || inner.height == 0 {
        return;
    }

    let now = app.now_track().map(|t| t.id.clone());
    let playing = now.is_some() && app.play_state != PlayState::Stopped;
    let fresh = playing && app.lyrics_id == now;
    let notice: Option<Vec<Line>> = match &app.lyrics {
        _ if !playing => Some(vec![Line::styled("Nothing playing", dim())]),
        LyricsState::Ready(_) if fresh => None,
        LyricsState::Missing if fresh => Some(vec![
            Line::styled("No lyrics found", Style::new().fg(Color::Gray)),
            Line::styled("not every song has them", dim()),
        ]),
        LyricsState::Failed(e) if fresh => Some(vec![
            Line::styled("Couldn't load lyrics", Style::new().fg(Color::Red)),
            Line::styled(e.clone(), dim()),
        ]),
        _ => Some(vec![Line::styled(
            format!("{} Searching lyrics…", SPINNER[app.tick % SPINNER.len()]),
            Style::new().fg(Color::Yellow),
        )]),
    };
    if let Some(lines) = notice {
        let h = (lines.len() as u16 + 1).min(inner.height);
        let rect = Rect {
            y: inner.y + (inner.height - h) / 2,
            height: h,
            ..inner
        };
        f.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true }),
            rect,
        );
        return;
    }

    let LyricsState::Ready(lyrics) = &app.lyrics else {
        return;
    };
    let (rows, focus) = lyric_rows(
        lyrics,
        app.position,
        inner.width as usize,
        full,
        layout == LyricsLayout::Cover,
        app.accent,
    );
    let height = inner.height as usize;
    let max_start = rows.len().saturating_sub(height);
    let start = if lyrics.synced {
        focus.map_or(0, |r| r.saturating_sub(height / 2))
    } else {
        app.lyrics_scroll
    }
    .min(max_start);
    app.lyrics_scroll = start;
    let visible: Vec<Line> = rows.into_iter().skip(start).take(height).collect();
    let align = if layout == LyricsLayout::Full {
        Alignment::Center
    } else {
        Alignment::Left
    };
    f.render_widget(Paragraph::new(visible).alignment(align), inner);
}

fn draw_toast(f: &mut Frame, app: &App, body: Rect) {
    let Some(s) = app.visible_status() else {
        return;
    };
    if body.width < 16 || body.height < 5 {
        return;
    }
    let (icon, color) = match s.level {
        Level::Error => ("✖", Color::Red),
        Level::Info => ("●", Color::Green),
    };
    let max_text = (body.width as usize).saturating_sub(8).min(120);
    let mut text: String = s.text.lines().next().unwrap_or("").to_string();
    if text.chars().count() > max_text {
        text = text
            .chars()
            .take(max_text.saturating_sub(1))
            .collect::<String>()
            + "…";
    }
    let w = (text.chars().count() as u16 + 6).min(body.width);
    let rect = Rect::new(
        body.right().saturating_sub(w + 1).max(body.x),
        body.bottom().saturating_sub(4),
        w,
        3,
    );
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(format!(" {icon} "), Style::new().fg(color).bold()),
            Span::styled(text, Style::new().fg(Color::White)),
        ]))
        .block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(color)),
        ),
        rect,
    );
}

fn draw_info(f: &mut Frame, app: &App, area: Rect) {
    let Some(t) = &app.info_track else {
        return;
    };
    let rows: Vec<(&str, String)> = vec![
        ("Title", t.title.clone()),
        ("Artist", t.artist.clone()),
        ("Album", t.album.clone().unwrap_or_else(|| "—".into())),
        (
            "Length",
            t.duration.map_or("—".into(), |d| fmt_time(d as f64)),
        ),
        ("ID", t.id.clone()),
    ];
    let label_w = 8usize;
    let widest = rows
        .iter()
        .map(|(_, v)| v.chars().count())
        .max()
        .unwrap_or(0);
    let w = ((label_w + widest + 6).max(40) as u16).min(area.width.min(80));
    let value_w = (w as usize).saturating_sub(label_w + 4).max(1);
    let mut lines: Vec<Line> = Vec::new();
    for (k, v) in &rows {
        let mut parts = wrap_words(v, value_w).into_iter();
        let first = parts.next().unwrap_or_default();
        lines.push(Line::from(vec![
            Span::styled(format!(" {k:<label_w$}"), header_style()),
            Span::styled(first, Style::new().fg(Color::White)),
        ]));
        for rest in parts {
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(label_w + 1)),
                Span::styled(rest, Style::new().fg(Color::White)),
            ]));
        }
    }
    let popup = popup_rect(area, w, lines.len() as u16 + 2, false);
    if popup.width < 12 || popup.height < 3 {
        return;
    }
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(app.accent))
                .title(Span::styled(
                    " ♪ Song info ",
                    Style::new().fg(app.accent).bold(),
                ))
                .title_bottom(Line::styled(" any key to close ", dim()).right_aligned()),
        ),
        popup,
    );
}

fn popup_rect(area: Rect, want_w: u16, want_h: u16, top_third: bool) -> Rect {
    let w = want_w.min(area.width);
    let x = area.x + (area.width - w) / 2;
    let y = if top_third {
        area.y + area.height / 5
    } else {
        area.y + area.height.saturating_sub(want_h) / 2
    };
    let h = want_h.min(area.bottom().saturating_sub(y));
    Rect::new(x, y, w, h)
}

const CMD_INFO: &[(&str, &str)] = &[
    ("search", "search YouTube Music"),
    ("play", "play / resume  ·  play N plays row N"),
    ("pause", "pause playback"),
    ("resume", "resume playback"),
    ("toggle", "toggle pause"),
    ("stop", "stop playback"),
    ("next", "skip to the next track"),
    ("prev", "go back to the previous track"),
    ("quit", "exit drift"),
    ("add", "queue the selected result  ·  add N"),
    ("addall", "queue all results"),
    ("playall", "play all results"),
    (
        "download",
        "save audio files  ·  download [current|selected|all]",
    ),
    ("remove", "remove from the queue  ·  remove N"),
    ("clear", "empty the queue"),
    ("results", "show the Results tab"),
    ("queue", "show the Queue tab"),
    ("playlists", "show the Playlists tab"),
    ("recent", "show recently played songs"),
    ("mostplayed", "show songs ordered by play count"),
    ("volume", "set volume  ·  50 | +5 | -5"),
    ("seek", "seek  ·  90 | 1:30 | +10 | -10"),
    ("shuffle", "toggle shuffle"),
    ("repeat", "repeat  ·  off | all | one"),
    ("save", "save the queue as a playlist"),
    ("savealbum", "save album as a playlist  ·  savealbum [name]"),
    (
        "saveresults",
        "save results as a playlist  ·  saveresults [name]",
    ),
    ("load", "load a playlist into the queue"),
    ("append", "append a playlist to the queue"),
    ("delpl", "delete a playlist"),
    ("addto", "add the selected track to a playlist"),
    ("import", "import a YouTube / YT Music playlist URL"),
    ("artist", "songs by the selected artist"),
    ("similar", "radio: songs similar to the selected one"),
    (
        "album",
        "open the selected song's album, or :album <query> to search",
    ),
    ("playlist", "search YouTube Music playlists"),
    ("lyrics", "show or hide the lyrics panel"),
    ("worldradio", "open the world radio browser"),
    ("help", "show key bindings"),
];

fn cmd_info(name: &str) -> &'static str {
    CMD_INFO
        .iter()
        .find(|(n, _)| *n == name)
        .map_or("", |(_, d)| *d)
}

fn draw_palette(f: &mut Frame, app: &App, area: Rect) {
    const MAX_ROWS: usize = 8;
    let search = app.cmd_search;
    let matches = app.command_matches();
    let recent = if search && app.cmd_buf.is_empty() {
        app.recent_searches(4)
    } else {
        Vec::new()
    };
    let first_word = app.cmd_buf.split_whitespace().next().unwrap_or("");
    let typing_args = !search && app.cmd_buf.contains(' ');

    let list_rows = if search {
        2 + if recent.is_empty() {
            0
        } else {
            recent.len() + 1
        }
    } else if typing_args {
        1
    } else {
        matches.len().clamp(1, MAX_ROWS)
    };
    let want_h = 2 + 1 + 1 + list_rows as u16;
    let popup = popup_rect(area, 64, want_h, true);
    if popup.width < 12 || popup.height < 3 {
        return;
    }

    let (title, prompt) = if search {
        (
            format!(" Search YouTube Music · {} ", app.search_kind.label()),
            " / ".to_string(),
        )
    } else {
        (" Command ".to_string(), " : ".to_string())
    };
    let footer = if search {
        " ↑↓ type · Ctrl-↑↓ history · ⏎ search · Esc close "
    } else {
        " ⏎ run · Tab complete · Esc close "
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(app.accent))
        .title(Span::styled(title, Style::new().fg(app.accent).bold()))
        .title_bottom(Line::styled(footer, dim()).right_aligned());
    let inner = block.inner(popup);
    f.render_widget(Clear, popup);
    f.render_widget(block, popup);

    let [input, sep, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(inner);

    let prompt_w = prompt.chars().count();
    let avail = (input.width as usize).saturating_sub(prompt_w + 1);
    let chars: Vec<char> = app.cmd_buf.chars().collect();
    let shown: String = chars[chars.len().saturating_sub(avail)..].iter().collect();
    let shown_w = shown.chars().count();
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(prompt, Style::new().fg(Color::Black).bg(app.accent).bold()),
            Span::raw(" "),
            Span::styled(shown, Style::new().fg(Color::White)),
        ])),
        input,
    );
    if input.width as usize > prompt_w + 1 {
        f.set_cursor_position((input.x + (prompt_w + 1 + shown_w) as u16, input.y));
    }
    f.render_widget(
        Paragraph::new("─".repeat(sep.width as usize)).style(dim()),
        sep,
    );

    let mut lines: Vec<Line> = Vec::new();
    if search {
        let mut type_line = vec![Span::styled(" Search as ", dim())];
        for (i, kind) in SearchKind::ALL.into_iter().enumerate() {
            if i > 0 {
                type_line.push(Span::raw("  "));
            }
            let style = if kind == app.search_kind {
                Style::new().fg(Color::Black).bg(app.accent).bold()
            } else {
                Style::new().fg(Color::Gray)
            };
            type_line.push(Span::styled(format!(" {} ", kind.label()), style));
        }
        lines.push(Line::from(type_line));
        lines.push(Line::styled(
            " ↑↓ choose type · Enter search · Ctrl-↑↓ history",
            dim(),
        ));
        if !recent.is_empty() {
            lines.push(Line::styled(
                " Recent searches",
                Style::new().fg(app.accent).bold(),
            ));
            for r in recent {
                lines.push(Line::from(vec![
                    Span::styled("  ↺ ", Style::new().fg(app.accent)),
                    Span::styled(r.to_string(), Style::new().fg(Color::Gray)),
                ]));
            }
        }
    } else if typing_args {
        let d = cmd_info(first_word);
        lines.push(if d.is_empty() {
            Line::styled(" ⏎ run", dim())
        } else {
            Line::from(vec![
                Span::styled(
                    format!(" {first_word} "),
                    Style::new().fg(app.accent).bold(),
                ),
                Span::styled(d, dim()),
            ])
        });
    } else if matches.is_empty() {
        lines.push(Line::styled(
            " no matching command",
            Style::new().fg(Color::Red),
        ));
    } else {
        let sel = app.cycling().then_some(app.cmd_sel);
        let visible = MAX_ROWS.min(list.height as usize);
        let start = sel.map_or(0, |s| (s + 1).saturating_sub(visible));
        let width = list.width as usize;
        for (i, name) in matches.iter().enumerate().skip(start).take(visible) {
            let text = format!(" {name:<10}{}", cmd_info(name));
            let text: String = text.chars().take(width).collect();
            lines.push(if Some(i) == sel {
                let pad = width.saturating_sub(text.chars().count());
                Line::styled(
                    format!("{}{}", cursor_text(&text), " ".repeat(pad)),
                    selected_style(app.accent),
                )
            } else {
                Line::from(vec![
                    Span::styled(
                        text.chars().take(11).collect::<String>(),
                        Style::new().fg(app.accent),
                    ),
                    Span::styled(text.chars().skip(11).collect::<String>(), dim()),
                ])
            });
        }
    }
    f.render_widget(Paragraph::new(lines), list);
}

fn draw_menu(f: &mut Frame, app: &App, area: Rect) {
    let items = &app.menu_items;
    if items.is_empty() {
        return;
    }
    let label_w = items
        .iter()
        .map(|i| i.label.chars().count())
        .max()
        .unwrap_or(0);
    let detail_w = items
        .iter()
        .map(|i| i.detail.chars().count())
        .max()
        .unwrap_or(0);
    let body_w = 5 + label_w + if detail_w > 0 { detail_w + 3 } else { 0 } + 2;
    let title_w = app.menu_title.chars().count() + 6;
    let w = body_w.max(title_w).clamp(34, 60) as u16;
    let popup = popup_rect(area, w, items.len() as u16 + 2, false);
    if popup.width < 12 || popup.height < 3 {
        return;
    }

    let max_title = (popup.width as usize).saturating_sub(8);
    let mut title: String = app.menu_title.chars().take(max_title).collect();
    if app.menu_title.chars().count() > max_title {
        title.push('…');
    }
    let title = if app.menu_sub {
        format!(" {title} ")
    } else {
        format!(" ♪ {title} ")
    };
    let footer = if app.menu_sub {
        " ⏎ add · Esc back "
    } else {
        " ⏎ select · Esc close "
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(app.accent))
        .title(Span::styled(title, Style::new().fg(app.accent).bold()))
        .title_bottom(Line::styled(footer, dim()).right_aligned());
    let inner = block.inner(popup);
    f.render_widget(Clear, popup);
    f.render_widget(block, popup);

    let width = inner.width as usize;
    let accent = app.accent;
    let visible = inner.height as usize;
    let start = (app.menu_sel + 1).saturating_sub(visible);
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, it)| {
            let key = if it.key == NO_KEY { ' ' } else { it.key };
            let label = format!("{:<label_w$}", it.label);
            let selected = i == app.menu_sel;
            if selected {
                let mut text = format!(" {key}  {label}");
                if !it.detail.is_empty() {
                    text.push_str(&format!("   {}", it.detail));
                }
                let text: String = text.chars().take(width).collect();
                let pad = width.saturating_sub(text.chars().count());
                return Line::styled(
                    format!("{}{}", cursor_text(&text), " ".repeat(pad)),
                    selected_style(accent),
                );
            }
            let danger = matches!(
                it.action,
                MenuAction::Remove | MenuAction::DeletePlaylist | MenuAction::ClearQueue
            );
            let label_style = if danger {
                Style::new().fg(Color::Red)
            } else {
                Style::new().fg(Color::White)
            };
            let mut spans = vec![
                Span::raw(" "),
                Span::styled(key.to_string(), Style::new().fg(Color::Yellow).bold()),
                Span::raw("  "),
                Span::styled(label, label_style),
            ];
            if !it.detail.is_empty() {
                spans.push(Span::styled(format!("   {}", it.detail), dim()));
            }
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_confirm(f: &mut Frame, app: &App, area: Rect) {
    let name = app.pending_delete.as_deref().unwrap_or_default();
    let msg = format!(" Delete playlist \u{201c}{name}\u{201d}? ");
    let w = (msg.chars().count() as u16 + 4).max(34);
    let popup = popup_rect(area, w, 5, false);
    if popup.width < 12 || popup.height < 3 {
        return;
    }
    let lines = vec![
        Line::styled(msg, Style::new().fg(Color::White).bold()),
        Line::from(vec![
            Span::styled(" y ", Style::new().fg(Color::Black).bg(Color::Red).bold()),
            Span::styled(" delete   ", dim()),
            Span::styled(" any other key ", Style::new().fg(Color::Gray)),
            Span::styled(" cancel", dim()),
        ]),
    ];
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines).alignment(Alignment::Center).block(
            Block::bordered()
                .border_type(BorderType::Rounded)
                .title(" Confirm ")
                .border_style(Style::new().fg(Color::Yellow)),
        ),
        popup,
    );
}

type HelpEntries = &'static [(&'static str, &'static str)];

const HELP_START: HelpEntries = &[
    ("QUICK START", "#"),
    ("/", "search for songs, albums or playlists"),
    ("Enter", "play the selected row"),
    ("Space", "pause / resume"),
    ("a", "add the selected song to the queue"),
    ("R", "open the world radio browser"),
    ("G", "open the song menu"),
    (":", "command palette (see the Commands page)"),
    ("?", "open this help"),
    ("q", "quit"),
    ("HELP PAGES", "#"),
    ("→ l Tab  / ← h S-Tab", "next / previous page"),
    ("1 - 6", "jump straight to a page"),
    ("j k  PgUp PgDn", "scroll a long page"),
    ("g  G", "top / bottom of the page"),
    ("q  Esc  ?  Enter", "close help"),
];

const HELP_NAV: HelpEntries = &[
    ("NAVIGATION", "#"),
    ("j k / ↓ ↑", "move (counts work: 5j)"),
    ("gg  ge  Home  End", "top / bottom (5gg or 5ge → row 5)"),
    ("Ctrl-d  Ctrl-u", "half page down / up"),
    ("Tab  S-Tab", "cycle Results / Queue / Playlists / History"),
    ("Q", "show or hide the queue panel"),
    (
        "gr  gq  gp  gh  gm",
        "jump to Results / Queue / Playlists / Recent / Most Played",
    ),
];

const HELP_PLAY: HelpEntries = &[
    ("PLAYBACK", "#"),
    (
        "Enter",
        "play selected (on a playlist: load it; inside one: play from there)",
    ),
    ("Space", "pause / resume"),
    ("n  N  (or > <)", "next / previous track"),
    ("h l  / ← →", "seek -5s / +5s (counts: 6l)"),
    ("+  -", "volume up / down"),
    ("s  r", "toggle shuffle / cycle repeat"),
    (
        "Ctrl-V  V",
        "toggle the audio visualizer / rotate its 33 modes (audio from the system monitor)",
    ),
    (
        "L  F",
        "lyrics panel / cycle fullscreen lyrics + cover (Esc closes)",
    ),
    (
        "ga  or  :artist",
        "songs by the artist of the selected song; a popup asks which one when there are several",
    ),
    (
        "gb  or  :album",
        "open the album of the selected song; :album <query> searches albums",
    ),
    (
        ":playlist <query>",
        "search YouTube Music playlists (pick one, then ⏎)",
    ),
    (
        "gs  or  :similar",
        "radio: load songs similar to the selected one and start playing them",
    ),
    ("WORLD RADIO  ( R )", "#"),
    ("R  Esc", "open / close the world radio browser"),
    ("1  2", "browse countries or genres"),
    ("j k  Tab  ← →", "move / switch between the two panes"),
    ("Enter", "browse a country or genre; play a station"),
    ("/", "search stations by name"),
    ("s  r", "change sort order / refresh"),
    ("a", "queue the highlighted station"),
];

const HELP_LIBRARY: HelpEntries = &[
    ("QUEUE", "#"),
    ("a  A  P", "add selected / add all / play all results"),
    (
        "dd  x",
        "remove from queue / delete playlist / delete track in a playlist",
    ),
    ("J K", "move queue or playlist item down / up"),
    ("PLAYLISTS", "#"),
    ("→ or l", "open the highlighted playlist"),
    ("← h Esc Backspace", "back to the playlist list"),
    ("DOWNLOADS", "#"),
    ("D", "download the current song to audio.download_dir"),
    ("gd", "download the highlighted song"),
    (
        "gD",
        "download the album, playlist, queue or all loaded results",
    ),
    (
        ":download [target]",
        "target: current (default), selected or all; alias :dl",
    ),
    (
        "d in album picker",
        "download the whole album or playlist; Enter opens it to choose one song",
    ),
];

const HELP_MENU: HelpEntries = &[
    ("SONG MENU  ( G )", "#"),
    ("G", "menu for the highlighted song or playlist"),
    ("j k  ⏎", "move / choose (the yellow letter is a shortcut)"),
    (
        "p n a g s b l",
        "play · next · queue · artist · similar · album · playlist",
    ),
    ("x i", "remove · song info"),
    ("Esc  q  G", "close (Esc goes back from a sub-menu)"),
];

const HELP_CMDS: HelpEntries = &[
    ("COMMANDS  ( : or / )", "#"),
    (
        ":search \"q\"",
        "search songs; / then ↑↓ switches Songs / Albums / Playlists",
    ),
    (":play [N]", "play or resume; N plays row N"),
    (":pause :resume :stop", "playback state"),
    (":next  :prev", "skip"),
    (":seek 90 | 1:30 | +10", "absolute or relative seek"),
    (":vol 50 | +5", "set or change the volume"),
    (":shuffle  :repeat [m]", "modes: off, all or one"),
    (":add [N]  :addall", "queue a result / all results"),
    (
        ":playall  :remove [N]",
        "play all results / remove from queue",
    ),
    (":clear", "empty the queue"),
    (":recent  :mostplayed", "show recently or most played songs"),
    (
        ":save n  :load n",
        "save the queue as a playlist / load one (:save! n replaces an existing one)",
    ),
    (
        ":savealbum [n]",
        "save album or current album results as a playlist",
    ),
    (":saveresults [n]", "save current results as a playlist"),
    (
        ":append n  :delpl n",
        "append a playlist to the queue / delete it",
    ),
    (":addto n", "add the selected track to playlist n"),
    (":import URL", "load a YouTube / YT Music playlist"),
    (":artist", "same as ga"),
    (":similar", "same as gs (also :radio)"),
    (
        ":worldradio",
        "open the world radio browser (also :stations)",
    ),
    (":album [q]", "same as gb, or search albums"),
    (":lyrics", "same as L"),
    (
        ":visualizer  :vismode",
        "toggle visualizer / next mode (aliases :vis, :visualizermode)",
    ),
    (":quit  (or q, Ctrl-c)", ""),
];

const HELP_PAGES: &[(&str, HelpEntries)] = &[
    ("Start", HELP_START),
    ("Navigate", HELP_NAV),
    ("Playback", HELP_PLAY),
    ("Library", HELP_LIBRARY),
    ("Menus", HELP_MENU),
    ("Commands", HELP_CMDS),
];

pub fn help_page_count() -> usize {
    HELP_PAGES.len()
}

const HELP_KEY_W: usize = 24;

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let cur_len = cur.chars().count();
        if !cur.is_empty() && cur_len + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn help_lines(entries: HelpEntries, inner_w: usize, accent: Color) -> Vec<Line<'static>> {
    let key_w = HELP_KEY_W.min(inner_w / 2).max(1);
    let desc_w = inner_w.saturating_sub(key_w);
    let key_style = Style::new().fg(accent).add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> = Vec::new();

    for (k, d) in entries {
        if *d == "#" {
            if !lines.is_empty() {
                lines.push(Line::raw(""));
            }
            lines.push(Line::from(vec![
                Span::styled("▎ ", Style::new().fg(accent)),
                Span::styled(k.to_string(), header_style()),
            ]));
            continue;
        }
        let mut desc = wrap_words(d, desc_w).into_iter();
        if k.chars().count() < key_w {
            let first = desc.next().unwrap_or_default();
            lines.push(Line::from(vec![
                Span::styled(format!("{k:<key_w$}"), key_style),
                Span::raw(first),
            ]));
        } else {
            for part in wrap_words(k, inner_w) {
                lines.push(Line::styled(part, key_style));
            }
        }
        for rest in desc {
            lines.push(Line::from(vec![
                Span::raw(" ".repeat(key_w)),
                Span::raw(rest),
            ]));
        }
    }
    lines
}

fn draw_artist_picker(f: &mut Frame, app: &App, area: Rect) {
    let n = app.artist_opts.len() as u16;
    let widest = app
        .artist_opts
        .iter()
        .map(|a| a.chars().count())
        .max()
        .unwrap_or(0) as u16;
    let w = (widest + 10).max(34).min(area.width);
    let h = (n + 3).min(area.height);
    let popup = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    let visible = h.saturating_sub(3) as usize;
    let start = (app.artist_sel + 1).saturating_sub(visible);
    let mut lines: Vec<Line> = app
        .artist_opts
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, name)| {
            let text = format!(" {} {name}", i + 1);
            if i == app.artist_sel {
                Line::styled(cursor_text(&text), selected_style(app.accent))
            } else {
                Line::raw(text)
            }
        })
        .collect();
    lines.push(Line::styled(" Enter/1-9 select · Esc cancel", dim()));
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(" Go to which artist? ")
                .border_style(Style::new().fg(Color::Yellow)),
        ),
        popup,
    );
}

fn draw_collection_picker(f: &mut Frame, app: &App, area: Rect) {
    let n = app.picks.len();
    let w = area.width.min(78);
    let h = (n as u16).saturating_add(3).min(area.height);
    let visible = h.saturating_sub(3) as usize;
    let start = if app.pick_sel < visible {
        0
    } else {
        app.pick_sel + 1 - visible
    };
    let popup = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    let inner = w.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = app
        .picks
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, c)| {
            let mut text = format!(" {:>2} {}", i + 1, c.title);
            if !c.subtitle.is_empty() {
                text.push_str(&format!("  ·  {}", c.subtitle));
            }
            let text: String = text.chars().take(inner).collect();
            if i == app.pick_sel {
                let pad = inner.saturating_sub(text.chars().count());
                Line::styled(
                    format!("{}{}", cursor_text(&text), " ".repeat(pad)),
                    selected_style(app.accent),
                )
            } else {
                Line::raw(text)
            }
        })
        .collect();
    lines.push(Line::styled(
        " Enter open · d download all · s save playlist · j k move · Esc cancel",
        dim(),
    ));
    f.render_widget(Clear, popup);
    f.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(format!(" {} ", app.pick_title))
                .border_style(Style::new().fg(Color::Yellow)),
        ),
        popup,
    );
}

fn help_tab_bar(page: usize, width: usize, accent: Color) -> Line<'static> {
    let label = |i: usize, title: &str| format!(" {} {title} ", i + 1);
    let full: usize = HELP_PAGES
        .iter()
        .enumerate()
        .map(|(i, (title, _))| label(i, title).chars().count() + 1)
        .sum();
    let compact = full > width;

    let mut spans = Vec::new();
    for (i, (title, _)) in HELP_PAGES.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(if i == page {
            Span::styled(
                label(i, title),
                Style::new().fg(Color::Black).bg(accent).bold(),
            )
        } else if compact {
            Span::styled(format!(" {} ", i + 1), dim())
        } else {
            Span::styled(label(i, title), dim())
        });
    }
    Line::from(spans)
}

fn draw_help(f: &mut Frame, app: &mut App, area: Rect) {
    let w = area.width.min(84);
    let h = area.height.min(26);
    let popup = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };

    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(" Help ")
        .border_style(Style::new().fg(Color::Yellow));
    let inner = block.inner(popup);
    f.render_widget(Clear, popup);
    f.render_widget(block, popup);
    if inner.height < 4 || inner.width < 10 {
        return;
    }

    let [tabs, rule, content, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let pad = Margin::new(1, 0);
    let (tabs, content, footer) = (tabs.inner(pad), content.inner(pad), footer.inner(pad));

    let page = app.help_page;
    let lines = help_lines(HELP_PAGES[page].1, content.width as usize, app.accent);
    let visible = content.height as usize;
    let max_scroll = lines.len().saturating_sub(visible);
    app.help_scroll = app.help_scroll.min(max_scroll);
    let scroll = app.help_scroll;

    let up = if scroll > 0 { "▲" } else { " " };
    let down = if scroll < max_scroll { "▼" } else { " " };
    let [left, right] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(2)]).areas(footer);

    f.render_widget(
        Paragraph::new(help_tab_bar(page, tabs.width as usize, app.accent)),
        tabs,
    );
    f.render_widget(
        Paragraph::new(Line::styled("─".repeat(rule.width as usize), dim())),
        rule,
    );
    f.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(scroll)
                .take(visible)
                .collect::<Vec<_>>(),
        ),
        content,
    );
    f.render_widget(
        Paragraph::new(Line::styled(
            format!("←/→ page {}/{} · q close", page + 1, HELP_PAGES.len()),
            dim(),
        )),
        left,
    );
    f.render_widget(
        Paragraph::new(Line::styled(format!("{up}{down}"), dim())),
        right,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::radio::{Country, Filter, Station, Tag};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use std::sync::mpsc;

    fn text(term: &Terminal<TestBackend>) -> String {
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn active_lyric_gets_fullscreen_spotlight() {
        let lyrics = Lyrics {
            lines: crate::lyrics::parse_lrc(
                "[00:00.00]first line\n[00:10.00]current line\n[00:20.00]third line",
            ),
            synced: true,
        };
        let (rows, focus) = lyric_rows(&lyrics, 11.0, 40, true, true, Color::Cyan);
        let focus = focus.unwrap();
        let active = &rows[focus];
        let active_text: String = active
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(active_text.contains("current"));
        assert_eq!(active.spans[0].style.bg, Some(LYRIC_HIGHLIGHT_BG));
        assert_eq!(rows[focus - 1].width(), 0);
        assert_eq!(rows[focus + 1].width(), 0);
        assert_eq!(rows[focus + 2].width(), 0);
        assert!(active.width() <= 40);

        let (panel, focus) = lyric_rows(&lyrics, 11.0, 40, false, false, Color::Cyan);
        assert!(panel[focus.unwrap()]
            .spans
            .iter()
            .all(|span| span.style.bg.is_none()));
    }

    #[test]
    fn visualizer_uses_lower_half_and_pause_symbol_stays() {
        let _guard = crate::app::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("drift-vis-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DRIFT_CONFIG_DIR", &dir);
        std::env::set_var("DRIFT_STATE_DIR", &dir);

        let track = Track {
            id: "aaaaaaaaaaa".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            artists: Vec::new(),
            album: None,
            duration: Some(100),
            stream_url: None,
        };
        let (tx, _rx) = mpsc::channel();
        let mut app = App::new(tx);
        app.results = vec![track.clone()];
        app.queue = vec![track];
        app.current = Some(0);
        app.play_state = PlayState::Paused;
        app.visualizer.mode = 0;

        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let pause_column = |term: &Terminal<TestBackend>| {
            let buffer = term.backend().buffer();
            (0..100)
                .find(|&x| (0..24).any(|y| buffer[(x, y)].symbol() == "⏸"))
                .expect("pause symbol missing")
        };
        term.draw(|f| draw(f, &mut app)).unwrap();
        let original_pause_x = pause_column(&term);

        app.visualizer.enabled = true;
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert_eq!(pause_column(&term), original_pause_x, "pause symbol moved");
        let buffer = term.backend().buffer();
        let row_text = |term: &Terminal<TestBackend>, y: u16| -> String {
            let b = term.backend().buffer();
            (0..100).map(|x| b[(x, y)].symbol()).collect()
        };
        let title_y = (0..24)
            .find(|&y| row_text(&term, y as u16).contains("Visualizer ·"))
            .expect("visualizer title missing");
        assert!(
            title_y >= 11,
            "visualizer is not in the lower half: y={title_y}"
        );
        let rendered = text(&term);
        assert!(
            rendered.contains("Song"),
            "list should remain above it: {rendered}"
        );
        let bottom_baseline = (0..100)
            .filter(|&x| buffer[(x, 23)].symbol() == "▁")
            .count();
        assert_eq!(bottom_baseline, 0, "old bottom strip is still drawn");

        app.visualizer.next_mode();
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Visualizer · BarsDot"));

        // The playlist browser is the one screen without a navigable list.
        app.view = View::Playlists;
        app.store.playlists.insert("mix".into(), vec![]);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(!text(&term).contains("Visualizer ·"));
        app.open = Some("mix".into());
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Visualizer ·"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn radio_browser_renders() {
        let _guard = crate::app::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("drift-radio-ui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DRIFT_CONFIG_DIR", &dir);
        std::env::set_var("DRIFT_STATE_DIR", &dir);

        let (tx, _rx) = mpsc::channel();
        let mut app = App::new(tx);
        app.mode = Mode::Radio;
        app.radio_browser.countries = vec![Country {
            name: "Norway".into(),
            code: "NO".into(),
            region: "Europe".into(),
            station_count: 42,
        }];
        app.radio_browser.country_state.select(Some(0));
        app.radio_browser.tags = vec![Tag {
            name: "jazz".into(),
            station_count: 12,
        }];
        app.radio_browser.stations = vec![Station {
            name: "Good FM".into(),
            url: "https://radio.example/live".into(),
            country: "Norway".into(),
            country_code: "NO".into(),
            state: "Oslo".into(),
            tags: "jazz, smooth".into(),
            codec: "MP3".into(),
            bitrate: 128,
            votes: 10,
            homepage: String::new(),
        }];
        app.radio_browser.station_state.select(Some(0));
        app.radio_browser.filter = Filter::Country {
            code: "NO".into(),
            name: "Norway".into(),
        };

        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        let screen = text(&term);
        assert!(screen.contains("World Radio"));
        assert!(screen.contains("Countries"));
        assert!(screen.contains("Genres"));
        assert!(screen.contains("Europe"));
        assert!(screen.contains("Norway"));
        assert!(screen.contains("Stations"));
        assert!(screen.contains("Good FM"));
        assert!(screen.contains("128k"));

        app.radio_browser.searching = true;
        app.radio_browser.search_buf = "jazz".into();
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("jazz"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn check_queue_layout(app: &mut App) {
        app.view = View::Queue;
        app.mode = Mode::Normal;
        app.status = None;
        app.queue = vec![
            Track {
                id: "aaaaaaaaaaa".into(),
                title: "Queue Song".into(),
                artist: "Queue Artist".into(),
                artists: Vec::new(),
                album: Some("Queue Album".into()),
                duration: Some(200),
                stream_url: None,
            },
            Track {
                id: "bbbbbbbbbbb".into(),
                title: "Next Song".into(),
                artist: "Next Artist".into(),
                artists: Vec::new(),
                album: None,
                duration: Some(100),
                stream_url: None,
            },
        ];
        app.current = Some(0);
        app.play_state = PlayState::Playing;
        app.cover_id = Some("aaaaaaaaaaa".into());
        app.cover_thumb = Some(image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])));

        // At 100 columns the queue panel gets 32 on the left and the list 68.
        let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let screen = text(&term);
        assert!(screen.contains("Queue Song"));
        assert!(screen.contains("Up next"));
        assert!(screen.contains("Next Song"));
        assert!(screen.contains('▀'));

        let buffer = term.backend().buffer();
        let left_has = |needle: &str| {
            (0..28).any(|y| {
                (0..32)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .contains(needle)
            })
        };
        assert!(!left_has("Now playing"));
        assert!(!left_has("Queue Artist"));
        let find = |x0: u16, x1: u16, needle: &str, term: &Terminal<TestBackend>| {
            (0..28)
                .find_map(|y| {
                    let row: String = (x0..x1).map(|x| buffer[(x, y)].symbol()).collect();
                    row.find(needle).map(|x| (x0 as usize + x, y))
                })
                .unwrap_or_else(|| panic!("{needle:?} not found in: {}", text(term)))
        };

        // The brand is back at the top-left; tabs start where the list starts.
        let (brand_x, brand_y) = find(0, 32, "Drift", &term);
        assert_eq!(brand_y, 0);
        assert!(brand_x > 8 && brand_x < 24, "brand x={brand_x}");
        let (results_x, results_y) = find(32, 100, "Results", &term);
        assert_eq!((results_x, results_y), (32, 0));
        let (queue_tab_x, _) = find(32, 100, "Queue 2", &term);
        assert!(queue_tab_x > results_x);

        // The queue box is on the left, the song list on the right.
        let (list_title_x, _) = find(32, 100, "Queue Song", &term);
        assert!(list_title_x >= 32);
        let (_, up_next_y) = find(0, 32, "Up next", &term);
        let cover_y = (0..32)
            .find_map(|x| (1..28).find(|&y| buffer[(x, y)].symbol() == "▀"))
            .expect("queue panel cover not drawn");
        assert!(
            up_next_y <= 3 && up_next_y < cover_y,
            "up next {up_next_y}, cover {cover_y}"
        );

        // Short windows drop the panel and fall back to the plain queue table.
        let mut tiny = Terminal::new(TestBackend::new(60, 14)).unwrap();
        tiny.draw(|f| draw(f, app)).unwrap();
        assert!(text(&tiny).contains("Queue Song") && text(&tiny).contains("Queue (2)"));

        // The same queue panel stays on the left on the other tabs.
        app.view = View::Results;
        app.results = vec![Track {
            id: "ddddddddddd".into(),
            title: "Result Song".into(),
            artist: "Result Artist".into(),
            artists: Vec::new(),
            album: None,
            duration: Some(100),
            stream_url: None,
        }];
        app.states[View::Results.idx()].select(Some(0));
        let mut wide = Terminal::new(TestBackend::new(120, 28)).unwrap();
        wide.draw(|f| draw(f, app)).unwrap();
        let buffer = wide.backend().buffer();
        let find = |x0: u16, x1: u16, needle: &str, term: &Terminal<TestBackend>| {
            (0..28)
                .find_map(|y| {
                    let row: String = (x0..x1).map(|x| buffer[(x, y)].symbol()).collect();
                    row.find(needle).map(|x| (x0 as usize + x, y))
                })
                .unwrap_or_else(|| panic!("{needle:?} not found in: {}", text(term)))
        };

        let (results_x, _) = find(40, 120, "Results 1", &wide);
        assert_eq!(results_x, 40);
        let (result_song_x, _) = find(40, 120, "Result Song", &wide);
        assert!(result_song_x >= 40);
        let (_, up_next_y) = find(0, 40, "Up next", &wide);
        let cover_y = (1..28)
            .find(|&y| (0..40).any(|x| buffer[(x, y)].symbol() == "▀"))
            .expect("queue panel cover not drawn");
        assert!(
            up_next_y <= 3 && up_next_y < cover_y,
            "up next {up_next_y}, cover {cover_y}"
        );

        app.view = View::Queue;
        app.cover_thumb = None;
    }

    fn check_artwork_layout(app: &mut App) {
        app.status = None;
        app.queue = vec![Track {
            id: "aaaaaaaaaaa".into(),
            title: "Cover Song".into(),
            artist: "First Artist & Second Artist".into(),
            artists: vec!["First Artist".into(), "Second Artist".into()],
            album: None,
            duration: Some(90),
            stream_url: None,
        }];
        app.current = Some(0);
        app.play_state = PlayState::Playing;
        app.position = 27.0;
        app.duration = 90.0;
        app.lyrics_id = Some("aaaaaaaaaaa".into());
        app.lyrics = LyricsState::Ready(Lyrics {
            lines: crate::lyrics::parse_lrc("[00:00.00]First lyric\n[00:10.00]Second lyric"),
            synced: true,
        });
        app.cover_id = Some("aaaaaaaaaaa".into());
        let press = |app: &mut App, key| app.on_key(KeyEvent::new(key, KeyModifiers::NONE));
        press(app, KeyCode::Char('F'));
        assert!(app.mode == Mode::Lyrics);
        press(app, KeyCode::Char('F'));
        assert!(app.mode == Mode::LyricsArtwork);

        let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        assert!(text(&term).contains("Cover art unavailable"));
        assert!(!text(&term).contains("Now Playing"));

        // Without an image protocol the cover is drawn with half blocks.
        app.cover_thumb = Some(image::RgbImage::from_pixel(8, 8, image::Rgb([255, 0, 0])));
        term.draw(|f| draw(f, app)).unwrap();
        assert!(text(&term).contains('▀'));
        assert!(!text(&term).contains("Cover art unavailable"));
        app.cover_thumb = None;

        let mut picker = ratatui_image::picker::Picker::halfblocks();
        picker.set_protocol_type(ratatui_image::picker::ProtocolType::Kitty);
        app.set_image_picker(picker);
        app.on_event(crate::app::AppEvent::Cover {
            id: "aaaaaaaaaaa".into(),
            image: Some(image::RgbImage::from_pixel(16, 16, image::Rgb([255, 0, 0]))),
        });
        assert!(matches!(
            app.cover.as_ref().unwrap().protocol_type(),
            ratatui_image::protocol::StatefulProtocolType::Kitty(_)
        ));
        term.draw(|f| draw(f, app)).unwrap();
        assert!(text(&term).contains("\x1b_G"));
        let buffer = term.backend().buffer();
        let find = |needle: &str| {
            (1..32)
                .find_map(|y| {
                    let row: String = (0..120).map(|x| buffer[(x, y)].symbol()).collect();
                    row.find(needle).map(|x| (x, y))
                })
                .unwrap_or_else(|| panic!("{needle:?} not found in: {}", text(&term)))
        };
        let (title_x, title_y) = find("Cover Song");
        let (artist_x, artist_y) = find("First Artist, Second Artist");
        let (lyric_x, _) = find("First lyric");
        let (time_x, time_y) = find("0:27");
        assert!(title_x < lyric_x && artist_x < lyric_x && artist_y > title_y);
        assert!(time_x < lyric_x && time_y > artist_y);
        assert!(text(&term).contains("0:27") && text(&term).contains("-1:03"));
        assert!(text(&term).contains("☆"));
        assert!(!text(&term).contains("Now Playing"));
        assert!(!text(&term).contains("🔈") && !text(&term).contains("⏸"));

        // Stale artwork is hidden immediately when playback changes tracks.
        app.cover_id = Some("bbbbbbbbbbb".into());
        term.draw(|f| draw(f, app)).unwrap();
        assert!(text(&term).contains("Loading cover"));
        app.cover_id = app.lyrics_id.clone();
        app.cover = None;
        term.draw(|f| draw(f, app)).unwrap();
        assert!(text(&term).contains("Cover art unavailable"));

        app.lyrics = LyricsState::Ready(Lyrics {
            lines: (0..30)
                .map(|i| crate::lyrics::Line {
                    at: 0.0,
                    text: format!("Verse {i}"),
                })
                .collect(),
            synced: false,
        });
        press(app, KeyCode::Char('j'));
        term.draw(|f| draw(f, app)).unwrap();
        assert_eq!(app.lyrics_scroll, 1);
        for (width, height) in [(80, 24), (50, 20)] {
            let mut small = Terminal::new(TestBackend::new(width, height)).unwrap();
            small.draw(|f| draw(f, app)).unwrap();
        }

        press(app, KeyCode::Char('F'));
        assert!(app.mode == Mode::Normal);
        press(app, KeyCode::Char('F'));
        press(app, KeyCode::Esc);
        assert!(app.mode == Mode::Normal);

        app.lyrics = LyricsState::Ready(Lyrics {
            lines: vec![crate::lyrics::Line {
                at: 0.0,
                text: "Original layout".into(),
            }],
            synced: false,
        });
        press(app, KeyCode::Char('F'));
        let mut original = Terminal::new(TestBackend::new(120, 32)).unwrap();
        original.draw(|f| draw(f, app)).unwrap();
        let row = (0..120)
            .map(|x| original.backend().buffer()[(x, 1)].symbol())
            .collect::<String>();
        assert!((52..=53).contains(&row.find("Original layout").unwrap()));
        press(app, KeyCode::Char('F'));
        press(app, KeyCode::Esc);
        assert!(app.mode == Mode::Normal);
    }

    #[test]
    fn open_playlist_renders() {
        let _guard = crate::app::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("drift-ui-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DRIFT_CONFIG_DIR", &dir);
        std::env::set_var("DRIFT_STATE_DIR", &dir);

        let (tx, _rx) = mpsc::channel();
        let mut app = App::new(tx);
        assert_eq!(app.view, View::Queue);
        check_queue_layout(&mut app);
        let t = |id: &str, title: &str| Track {
            id: id.into(),
            title: title.into(),
            artist: "Someone".into(),
            artists: Vec::new(),
            album: None,
            duration: Some(90),
            stream_url: None,
        };
        app.store.playlists.insert("empty".into(), vec![]);
        app.store.playlists.insert(
            "mix".into(),
            vec![
                t("aaaaaaaaaaa", "First Song"),
                t("bbbbbbbbbbb", "Second Song"),
            ],
        );
        let key = |app: &mut App, c| app.on_key(KeyEvent::new(c, KeyModifiers::NONE));

        let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
        key(&mut app, KeyCode::Tab);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Playlists"));

        key(&mut app, KeyCode::Right);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("This playlist is empty"));
        key(&mut app, KeyCode::Left);

        key(&mut app, KeyCode::Down);
        key(&mut app, KeyCode::Right);
        term.draw(|f| draw(f, &mut app)).unwrap();
        let s = text(&term);
        assert!(s.contains("First Song") && s.contains("Second Song") && s.contains("mix"));
        assert!(!s.contains("Preview"));

        let mut tiny = Terminal::new(TestBackend::new(20, 6)).unwrap();
        tiny.draw(|f| draw(f, &mut app)).unwrap();

        key(&mut app, KeyCode::Char(':'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Command"));
        key(&mut app, KeyCode::Tab);
        term.draw(|f| draw(f, &mut app)).unwrap();
        tiny.draw(|f| draw(f, &mut app)).unwrap();
        key(&mut app, KeyCode::Esc);
        key(&mut app, KeyCode::Char('/'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Search YouTube Music"));
        tiny.draw(|f| draw(f, &mut app)).unwrap();
        key(&mut app, KeyCode::Esc);

        key(&mut app, KeyCode::Char('G'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Play now"));
        tiny.draw(|f| draw(f, &mut app)).unwrap();
        key(&mut app, KeyCode::Char('l'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("New playlist"));
        key(&mut app, KeyCode::Esc);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains("Play now"));
        key(&mut app, KeyCode::Esc);
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(!text(&term).contains("Play now"));

        key(&mut app, KeyCode::Char('?'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        let s = text(&term);
        assert!(s.contains("QUICK START") && !s.contains(":quit"));
        key(&mut app, KeyCode::Char('6'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        let s = text(&term);
        assert!(s.contains(":search") && !s.contains(":quit"));
        key(&mut app, KeyCode::Char('G'));
        term.draw(|f| draw(f, &mut app)).unwrap();
        assert!(text(&term).contains(":quit"));
        tiny.draw(|f| draw(f, &mut app)).unwrap();
        let mut narrow = Terminal::new(TestBackend::new(12, 5)).unwrap();
        narrow.draw(|f| draw(f, &mut app)).unwrap();
        key(&mut app, KeyCode::Char('q'));

        check_artwork_layout(&mut app);

        app.mode = Mode::Menu;
        app.menu_items = (0..20)
            .map(|i| crate::app::MenuItem {
                key: NO_KEY,
                label: format!("Option {i}"),
                detail: String::new(),
                action: MenuAction::Info,
            })
            .collect();
        app.menu_sel = 19;
        let mut short = Terminal::new(TestBackend::new(60, 10)).unwrap();
        short.draw(|f| draw_menu(f, &app, f.area())).unwrap();
        assert!(text(&short).contains("Option 19"));
        app.artist_opts = (0..20).map(|i| format!("Artist {i}")).collect();
        app.artist_sel = 19;
        short
            .draw(|f| draw_artist_picker(f, &app, f.area()))
            .unwrap();
        assert!(text(&short).contains("Artist 19"));

        app.mode = Mode::Normal;
        app.on_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        short.draw(|f| draw_palette(f, &app, f.area())).unwrap();
        assert!(text(&short).contains("help"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
