pub mod chart;
pub(crate) mod content;
pub mod image;
pub(crate) mod pipeline;

use std::{fs, path::Path, time::SystemTime};

use ratatui::{
    layout::{Alignment, Constraint, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap},
    Frame,
};
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

#[cfg(unix)]
use std::{
    ffi::CStr,
    mem::MaybeUninit,
    os::unix::fs::{MetadataExt, PermissionsExt},
    ptr,
};

use super::{
    state::AppState,
    state::PreviewExpressionKey,
    std_comp_render::{
        render_empty_dataset, render_error, render_string, render_unsupported_rendering,
    },
};
use crate::{
    configure,
    error::AppError,
    h5f::{DatasetHandle, DatasetMetaState, H5FNode, HasPath, Node, ResolvedOpenMode},
    ui::{
        perf,
        render::{sprint_type_schema, MatrixRenderType},
    },
};

use self::{
    chart::{render_chart_preview, render_precomputed_chart_preview},
    image::render_img,
};

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.2} {} ({bytes} B)", UNITS[unit])
    }
}

fn format_timestamp(time: SystemTime) -> Option<String> {
    let date_time = OffsetDateTime::from(time);
    let date_time = UtcOffset::current_local_offset()
        .map(|offset| date_time.to_offset(offset))
        .unwrap_or(date_time);
    date_time.format(&Rfc3339).ok()
}

#[cfg(unix)]
fn format_permissions(metadata: &fs::Metadata) -> String {
    let mode = metadata.permissions().mode();
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    let symbolic: String = bits
        .into_iter()
        .map(|(bit, ch)| if mode & bit != 0 { ch } else { '-' })
        .collect();
    format!("{symbolic} ({:o})", mode & 0o777)
}

#[cfg(not(unix))]
fn format_permissions(metadata: &fs::Metadata) -> String {
    if metadata.permissions().readonly() {
        "read-only".to_string()
    } else {
        "read-write".to_string()
    }
}

fn truncate_left(text: &str, offset: usize) -> String {
    text.chars().skip(offset).collect()
}

fn truncate_left_line(line: &Line<'static>, offset: usize) -> Line<'static> {
    if offset == 0 {
        return line.clone();
    }

    let mut remaining = offset;
    let mut spans = Vec::new();
    for span in &line.spans {
        let content = span.content.as_ref();
        let content_len = content.chars().count();
        if remaining >= content_len {
            remaining -= content_len;
            continue;
        }

        let truncated = if remaining == 0 {
            content.to_string()
        } else {
            truncate_left(content, remaining)
        };
        spans.push(Span::styled(truncated, span.style));
        remaining = 0;
    }

    Line::from(spans)
}

fn plain_file_value(value: impl Into<String>) -> Line<'static> {
    Line::from(value.into())
}

#[cfg(unix)]
fn lookup_posix_name_buffer_size(kind: libc::c_int) -> usize {
    let size = unsafe { libc::sysconf(kind) };
    if size <= 0 {
        1024
    } else {
        size as usize
    }
}

#[cfg(unix)]
fn lookup_user_name(uid: u32) -> Option<String> {
    let mut buffer_size = lookup_posix_name_buffer_size(libc::_SC_GETPW_R_SIZE_MAX);
    for _ in 0..4 {
        let mut passwd = MaybeUninit::<libc::passwd>::uninit();
        let mut result = ptr::null_mut();
        let mut buffer = vec![0_u8; buffer_size];
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                passwd.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE {
            buffer_size *= 2;
            continue;
        }
        if status != 0 || result.is_null() {
            return None;
        }

        let passwd = unsafe { passwd.assume_init() };
        if passwd.pw_name.is_null() {
            return None;
        }

        return Some(
            unsafe { CStr::from_ptr(passwd.pw_name) }
                .to_string_lossy()
                .into_owned(),
        );
    }

    None
}

#[cfg(unix)]
fn lookup_group_name(gid: u32) -> Option<String> {
    let mut buffer_size = lookup_posix_name_buffer_size(libc::_SC_GETGR_R_SIZE_MAX);
    for _ in 0..4 {
        let mut group = MaybeUninit::<libc::group>::uninit();
        let mut result = ptr::null_mut();
        let mut buffer = vec![0_u8; buffer_size];
        let status = unsafe {
            libc::getgrgid_r(
                gid,
                group.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if status == libc::ERANGE {
            buffer_size *= 2;
            continue;
        }
        if status != 0 || result.is_null() {
            return None;
        }

        let group = unsafe { group.assume_init() };
        if group.gr_name.is_null() {
            return None;
        }

        return Some(
            unsafe { CStr::from_ptr(group.gr_name) }
                .to_string_lossy()
                .into_owned(),
        );
    }

    None
}

#[cfg(unix)]
fn format_posix_identity(value: u32, name: Option<String>) -> Line<'static> {
    let Some(name) = name else {
        return plain_file_value(value.to_string());
    };

    Line::from(vec![
        Span::raw(value.to_string()),
        Span::styled(
            format!(" ({name})"),
            Style::default().fg(configure::themed_color(|colors| colors.file.section_title)),
        ),
    ])
}

fn render_empty_group_preview(f: &mut Frame, area: &Rect) {
    let text = Text::from(vec![
        Line::from("This group is just chilling."),
        Line::from(""),
        Line::from("No preview expression lives here yet."),
        Line::from(""),
        Line::from("Add `H5V_PREVIEW_EXPR` if you want this pane"),
        Line::from("to wake up and draw a chart."),
        Line::from(""),
        Line::from("   (for now it is a cozy little folder void)"),
    ]);
    let paragraph = Paragraph::new(text)
        .style({
            let mut style =
                Style::default().fg(configure::themed_color(|colors| colors.text.primary));
            if configure::prefers_strong_text() {
                style = style.add_modifier(Modifier::BOLD);
            }
            style
        })
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(
                    Style::default()
                        .fg(configure::themed_color(|colors| colors.surface.break_line)),
                )
                .title(configure::configured_symbol(|symbols| {
                    symbols.title.empty_group
                }))
                .title_alignment(Alignment::Center),
        );
    f.render_widget(paragraph, *area);
}

fn render_group_preview_loading(f: &mut Frame, area: &Rect) {
    let text = Text::from(vec![
        Line::from("Evaluating H5V_PREVIEW_EXPR..."),
        Line::from(""),
        Line::from("The preview will update when the background worker finishes."),
    ]);
    let paragraph = Paragraph::new(text)
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(
                    Style::default()
                        .fg(configure::themed_color(|colors| colors.surface.break_line)),
                )
                .title(" preview ")
                .title_alignment(Alignment::Center),
        );
    f.render_widget(paragraph, *area);
}

fn render_file_preview(
    f: &mut Frame,
    area: &Rect,
    file: &hdf5_metno::File,
    selected_node: &mut H5FNode,
    state: &AppState,
) {
    let file_path = file.filename();
    let display_path = Path::new(&file_path);
    let metadata = match fs::metadata(display_path) {
        Ok(metadata) => metadata,
        Err(error) => {
            render_error(
                f,
                area,
                format!(
                    "Failed to read file metadata for '{}': {}",
                    file_path, error
                ),
            );
            return;
        }
    };

    let canonical_path = fs::canonicalize(display_path)
        .ok()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| file_path.clone());
    let file_name = display_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(file_path.as_str())
        .to_string();
    let modified = metadata
        .modified()
        .ok()
        .and_then(format_timestamp)
        .unwrap_or_else(|| "unavailable".to_string());
    let created = metadata
        .created()
        .ok()
        .and_then(format_timestamp)
        .unwrap_or_else(|| "unavailable".to_string());
    let accessed = metadata
        .accessed()
        .ok()
        .and_then(format_timestamp)
        .unwrap_or_else(|| "unavailable".to_string());

    let rows = vec![
        ("file name".to_string(), plain_file_value(file_name)),
        (
            "filesystem path".to_string(),
            plain_file_value(file_path.clone()),
        ),
        (
            "canonical path".to_string(),
            plain_file_value(canonical_path),
        ),
        ("hdf5 root path".to_string(), plain_file_value(file.name())),
        (
            "open mode".to_string(),
            plain_file_value(state.resolved_open_mode.label().to_string()),
        ),
        (
            "path type".to_string(),
            plain_file_value(if state.file_watch.linked {
                "opened through a symlink".to_string()
            } else {
                "direct file path".to_string()
            }),
        ),
        (
            "file size".to_string(),
            plain_file_value(format_size(metadata.len())),
        ),
        ("modified".to_string(), plain_file_value(modified)),
        ("created".to_string(), plain_file_value(created)),
        ("accessed".to_string(), plain_file_value(accessed)),
        (
            "permissions".to_string(),
            plain_file_value(format_permissions(&metadata)),
        ),
    ];

    #[cfg(unix)]
    let rows = {
        let mut rows = rows;
        rows.push((
            "owner uid".to_string(),
            format_posix_identity(metadata.uid(), lookup_user_name(metadata.uid())),
        ));
        rows.push((
            "group gid".to_string(),
            format_posix_identity(metadata.gid(), lookup_group_name(metadata.gid())),
        ));
        rows.push((
            "inode".to_string(),
            plain_file_value(metadata.ino().to_string()),
        ));
        rows.push((
            "hard links".to_string(),
            plain_file_value(metadata.nlink().to_string()),
        ));
        rows
    };

    #[cfg(not(unix))]
    let rows = rows;

    let outer = Block::default()
        .title(configure::configured_symbol(|symbols| {
            symbols.title.file_metadata
        }))
        .title_style(
            Style::default()
                .fg(configure::themed_color(|colors| colors.surface.panel_title))
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_style(
            Style::default().fg(configure::themed_color(|colors| colors.surface.break_line)),
        )
        .style(Style::default().bg(configure::themed_color(|colors| colors.surface.bg)));
    let inner = outer.inner(*area);
    f.render_widget(outer, *area);

    if inner.height == 0 {
        return;
    }

    let visible_rows = inner.height as usize;
    let max_offset = rows.len().saturating_sub(visible_rows.max(1));
    selected_node.line_offset = selected_node.line_offset.min(max_offset);
    let offset = selected_node.line_offset;
    let col_offset = selected_node.col_offset.max(0) as usize;
    let label_width = rows
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(12)
        .max(12) as u16;

    let table_rows = rows
        .into_iter()
        .skip(offset)
        .take(visible_rows)
        .enumerate()
        .map(|(index, (label, value))| {
            let bg = if index % 2 == 0 {
                configure::themed_color(|colors| colors.surface.bg)
            } else {
                configure::themed_color(|colors| colors.surface.bg_val1)
            };
            Row::new(vec![
                Cell::from(label).style(
                    Style::default()
                        .fg(configure::themed_color(|colors| colors.file.label))
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(truncate_left_line(&value, col_offset)).style({
                    let mut style =
                        Style::default().fg(configure::themed_color(|colors| colors.file.value));
                    if configure::prefers_strong_text() {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    style
                }),
            ])
            .style(Style::default().bg(bg))
        });

    let table = Table::new(
        table_rows,
        [Constraint::Length(label_width), Constraint::Min(10)],
    )
    .column_spacing(3)
    .block(
        Block::default()
            .title(" paths, timestamps, ownership, and access ")
            .title_style(
                Style::default().fg(configure::themed_color(|colors| colors.file.section_title)),
            ),
    );
    f.render_widget(table, inner);
}

fn compound_schema_preview_text(attr: &crate::h5f::DatasetMeta) -> String {
    let path = attr.virtual_path().unwrap_or(attr.display_name.as_str());
    format!(
        "Compound schema: {path}\n\n{}",
        sprint_type_schema(&attr.type_descriptor)
    )
}

pub fn render_preview(
    f: &mut Frame,
    area: &Rect,
    selected_node: &mut H5FNode,
    state: &mut AppState,
) {
    let _render_timer = perf::metrics().preview.render.start();
    let area_inner = area.inner(ratatui::layout::Margin {
        horizontal: 2,
        vertical: 1,
    });
    let node = selected_node.node.clone();

    if let Node::File(file) = node {
        render_file_preview(f, &area_inner, &file, selected_node, state);
        return;
    }

    if let Node::Group(_, meta) = node {
        match meta.preview_expr.as_deref() {
            Some(expression) => {
                let current_key = PreviewExpressionKey {
                    group_path: selected_node.node.path(),
                    expression: expression.to_string(),
                    expression_revision: state.multi_chart.expression_revision(),
                };
                if state.should_debounce_preview(&selected_node.node) {
                    render_group_preview_loading(f, &area_inner);
                    return;
                }
                if state.preview_expression_state.current_key.as_ref() != Some(&current_key)
                    && state.preview_expression_state.pending_key.as_ref() != Some(&current_key)
                {
                    state.chart_preview_state.ds_loaded = None;
                    state.chart_preview_state.protocol = None;
                    state.chart_preview_state.clipboard_image = None;
                    state.chart_preview_state.error = None;
                    state.chart_preview_state.ds_selection = None;
                    state.chart_preview_state.rendered_mode = None;
                    state.chart_preview_state.rendered_viewport = None;
                    state.chart_preview_state.rendered_size = None;
                    state.chart_preview_state.pending_key = None;
                    state.chart_preview_state.cached_previews.clear();
                    state.chart_preview_state.reset_viewport();
                    state.preview_expression_state.current_key = None;
                    state.preview_expression_state.data_preview = None;
                    state.preview_expression_state.error = None;
                    state.preview_expression_state.pending_key = Some(current_key.clone());
                    let _ = state.preview_expression_state.tx_load.send(
                        crate::ui::state::PreviewExpressionRequest {
                            key: current_key.clone(),
                            items: state.multi_chart.chart_items().to_vec(),
                            file_path: state.file.as_ref().map(|file| file.filename()),
                            open_mode: state.resolved_open_mode,
                        },
                    );
                }
                if state.preview_expression_state.current_key.as_ref() == Some(&current_key) {
                    if let Some(data_preview) = state.preview_expression_state.data_preview.clone()
                    {
                        if let Err(e) = render_precomputed_chart_preview(
                            f,
                            &area_inner,
                            selected_node,
                            state,
                            data_preview,
                        ) {
                            render_error(f, &area_inner, format!("Render chart error: {}", e));
                        }
                    } else if let Some(error) = state.preview_expression_state.error.clone() {
                        render_error(
                            f,
                            &area_inner,
                            format!("Error evaluating H5V_PREVIEW_EXPR: {}", error),
                        );
                    } else {
                        render_group_preview_loading(f, &area_inner);
                    }
                } else {
                    render_group_preview_loading(f, &area_inner);
                }
            }
            None => render_empty_group_preview(f, &area_inner),
        }
        return;
    }

    if let Node::Dataset(DatasetHandle::Loaded(dataset), DatasetMetaState::Loaded(attr)) = node {
        if state.resolved_open_mode == ResolvedOpenMode::ReadSwmr {
            if let Err(error) = dataset.refresh() {
                render_error(f, &area_inner, format!("Refresh dataset error: {}", error));
                return;
            }
        }
        if attr.is_empty() {
            render_empty_dataset(f, &area_inner);
            return;
        }
        if attr.is_compound_container() {
            render_string(
                f,
                &area_inner,
                selected_node,
                compound_schema_preview_text(&attr),
                None,
            );
            return;
        }
        if attr.is_opaque() {
            render_direct_content_preview(f, &area_inner, selected_node, state, &dataset, &attr);
            return;
        }
        match &attr.image {
            Some(image_type) => {
                match render_img(image_type, f, &area_inner, selected_node, state) {
                    Ok(Some(fallback_area)) => {
                        render_image_fallback(
                            f,
                            &fallback_area,
                            selected_node,
                            state,
                            &dataset,
                            &attr,
                        );
                    }
                    Ok(None) => {}
                    Err(e) => {
                        render_error(f, &area_inner, format!("Render img error: {}", e));
                    }
                }
            }
            None => {
                render_non_image_preview(f, &area_inner, selected_node, state, &dataset, &attr);
            }
        }
    }
}

fn render_non_image_preview(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    state: &mut AppState,
    dataset: &hdf5_metno::Dataset,
    meta: &crate::h5f::DatasetMeta,
) {
    if matches!(meta.matrixable, Some(MatrixRenderType::Strings)) || meta.matrixable.is_none() {
        render_direct_content_preview(f, area, node, state, dataset, meta);
    } else if matches!(meta.matrixable, Some(MatrixRenderType::ByteArray)) {
        render_unsupported_rendering(
            f,
            area,
            &node.node,
            "Use Matrix mode to inspect vlen byte arrays.",
        );
    } else if let Err(error) = render_chart_preview(f, area, node, state) {
        render_error(f, area, format!("Render chart error: {error}"));
    }
}

fn render_image_fallback(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    state: &mut AppState,
    dataset: &hdf5_metno::Dataset,
    meta: &crate::h5f::DatasetMeta,
) {
    let areas =
        ratatui::layout::Layout::vertical([Constraint::Length(2), Constraint::Min(0)]).split(*area);
    f.render_widget(
        Paragraph::new(vec![
            Line::from("Image preview unavailable. Showing data instead."),
            Line::from(state.img_state.error.as_deref().unwrap_or_default()),
        ])
        .style(Style::default().fg(configure::themed_color(|colors| colors.text.error)))
        .wrap(Wrap { trim: true }),
        areas[0],
    );
    // Chart pagination must not replace image-stack navigation, even on a bad frame.
    let image_page = state.page_state.clone();
    state.page_state = crate::ui::state::PageState {
        idx: 0,
        paged: crate::ui::state::PageType::Unpaged,
        page_count: 0,
    };
    render_non_image_preview(f, &areas[1], node, state, dataset, meta);
    state.page_state = image_page;
    state.img_state.protocol = None;
    state.img_state.clipboard_image = None;
}

fn render_direct_content_preview(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    state: &mut AppState,
    dataset: &hdf5_metno::Dataset,
    meta: &crate::h5f::DatasetMeta,
) {
    let (value_start, value_count) = crate::ui::state::direct_content_preview_page(
        &meta.shape,
        meta.data_bytesize,
        meta.is_opaque(),
        node.line_offset,
    );
    let paged = value_count > 0;
    if paged {
        node.line_offset = if meta.is_opaque() {
            value_start / 16
        } else {
            value_start
        };
    }
    let key = crate::ui::state::ContentPreviewKey {
        file_generation: state.content_generation,
        metadata_revision: state.navigation_generation,
        ds_path: node.node.path(),
        opaque: meta.is_opaque(),
        value_start,
        value_count,
    };
    if let Some(index) = state
        .content_preview_state
        .cached
        .iter()
        .position(|entry| entry.key == key)
    {
        let Some(entry) = state.content_preview_state.cached.remove(index) else {
            unreachable!("index came from the unchanged content cache");
        };
        let text = entry.text.clone();
        state.content_preview_state.cached.push_back(entry);
        if paged && !meta.is_opaque() {
            render_paged_content_preview(f, area, text, key.value_start, node.col_offset);
        } else if meta.is_opaque() && paged {
            render_direct_opaque_page(f, area, text, node.col_offset);
        } else {
            render_string(f, area, node, text, meta.hl.clone());
        }
        return;
    }
    if let Some((error_key, message)) = &state.content_preview_state.error {
        if error_key == &key {
            render_error(f, area, format!("Error: {message}"));
            return;
        }
    }
    if state.content_preview_state.pending_key.as_ref() != Some(&key) {
        state.content_preview_state.pending_key = Some(key.clone());
        state.content_preview_state.error = None;
        let _ =
            state
                .content_preview_state
                .tx_load
                .send(crate::ui::state::ContentPreviewWork::Load(
                    crate::ui::state::ContentPreviewRequest {
                        key,
                        dataset: dataset.clone(),
                        meta: meta.clone(),
                    },
                ));
    }
    render_error(
        f,
        area,
        if meta.is_opaque() {
            "Loading opaque preview..."
        } else {
            "Loading string preview..."
        },
    );
}

fn render_direct_opaque_page(f: &mut Frame, area: &Rect, text: String, col_offset: isize) {
    let text = text
        .lines()
        .take(area.height as usize)
        .map(|line| truncate_left(line, col_offset.max(0) as usize))
        .collect::<Vec<_>>()
        .join("\n");
    f.render_widget(
        Paragraph::new(text)
            .style(Style::default().fg(configure::themed_color(|colors| colors.text.primary)))
            .wrap(Wrap { trim: false }),
        *area,
    );
}

fn render_paged_content_preview(
    f: &mut Frame,
    area: &Rect,
    text: String,
    value_start: usize,
    col_offset: isize,
) {
    let lines = text
        .lines()
        .take(area.height as usize)
        .map(|line| truncate_left(line, col_offset.max(0) as usize))
        .collect::<Vec<_>>();
    let visible = lines.len().max(1);
    let width = (value_start + visible).to_string().len() as u16;
    let (number_area, text_area) = {
        let chunks =
            ratatui::layout::Layout::horizontal([Constraint::Length(width), Constraint::Min(0)])
                .spacing(1)
                .split(*area);
        (chunks[0], chunks[1])
    };
    let numbers = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if line == "..." {
                String::new()
            } else {
                (value_start + index + 1).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    f.render_widget(
        Paragraph::new(numbers)
            .style(Style::default().fg(configure::themed_color(|colors| colors.text.line_num)))
            .alignment(Alignment::Right),
        number_area,
    );
    f.render_widget(
        Paragraph::new(lines.join("\n"))
            .style(Style::default().fg(configure::themed_color(|colors| colors.text.primary)))
            .wrap(Wrap { trim: false }),
        text_area,
    );
}

pub fn render_string_preview(
    f: &mut Frame,
    area: &Rect,
    node: &mut H5FNode,
    state: &mut AppState,
) -> Result<(), AppError> {
    let (dataset, meta) = match &node.node {
        Node::Dataset(DatasetHandle::Loaded(ds), DatasetMetaState::Loaded(attr)) => {
            (ds.clone(), attr.clone())
        }
        _ => {
            render_unsupported_rendering(
                f,
                area,
                &node.node,
                "Selected node is not a dataset, cannot render string preview",
            );
            return Ok(());
        }
    };

    render_direct_content_preview(f, area, node, state, &dataset, &meta);
    Ok(())
}

pub fn preview_text_for_compound_schema(meta: &crate::h5f::DatasetMeta) -> Option<String> {
    meta.is_compound_container()
        .then(|| compound_schema_preview_text(meta))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::expect_used)]
mod tests {
    use super::truncate_left_line;
    use ratatui::{
        style::{Color, Style},
        text::{Line, Span},
    };

    #[test]
    fn truncate_left_line_preserves_remaining_styles() {
        let line = Line::from(vec![
            Span::raw("1000"),
            Span::styled(" (archie)", Style::default().fg(Color::Yellow)),
        ]);

        let truncated = truncate_left_line(&line, 5);

        assert_eq!(truncated.spans.len(), 1);
        assert_eq!(truncated.spans[0].content.as_ref(), "(archie)");
        assert_eq!(truncated.spans[0].style.fg, Some(Color::Yellow));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod image_fallback_tests;
