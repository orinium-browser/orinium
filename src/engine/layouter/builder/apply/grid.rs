//! Grid container and item properties.

use super::*;

pub(super) fn handles(name: &str) -> bool {
    matches!(
        name,
        "grid-template-columns"
            | "grid-template-rows"
            | "grid-template"
            | "grid"
            | "grid-template-areas"
            | "grid-area"
            | "grid-column"
            | "grid-row"
            | "grid-column-start"
            | "grid-column-end"
            | "grid-row-start"
            | "grid-row-end"
    )
}

pub(super) fn apply(
    name: &str,
    value: &SeparatedCssValues,
    ctx: &mut ApplyContext<'_>,
) -> Option<()> {
    let ApplyContext {
        style: style_ref,
        container_style: container_style_ref,
        text_flow_style: text_flow_style_ref,
        ..
    } = ctx;
    let style = &mut **style_ref;
    let container_style = &mut **container_style_ref;
    let text_flow_style = &mut **text_flow_style_ref;
    match (name, value.as_separated_slice()) {
        ("grid-template-columns", _) => {
            let (tracks, sizing) = parse_grid_tracks_with_sizing(name, value, text_flow_style)?;
            style.grid_template_columns = tracks;
            container_style.grid_column_sizing = sizing;
            container_style.grid_column_lines = named_grid_lines(value);
        }

        ("grid-template-rows", _) => {
            style.grid_template_rows = parse_grid_tracks(name, value, text_flow_style)?;
        }

        ("grid-template", _) => {
            // A shorthand resets every longhand it covers, so the areas are
            // overwritten even when the value names none.
            let template = parse_grid_template(value, text_flow_style)?;

            style.grid_template_rows = template.rows;
            style.grid_template_columns = template.columns;
            container_style.grid_column_sizing = template.column_sizing;
            style.grid_template_areas = template.areas;
        }

        ("grid", _) => {
            // A shorthand resets every longhand it covers.
            let template = parse_grid(value, text_flow_style)?;

            style.grid_template_rows = template.rows;
            style.grid_template_columns = template.columns;
            container_style.grid_column_sizing = template.column_sizing;
            style.grid_template_areas = template.areas;
        }

        ("grid-template-areas", _) => {
            style.grid_template_areas = parse_grid_template_areas(value)?;
        }

        ("grid-area", separated_css_values_pat![Keyword(area)]) => {
            style.grid_area = Some(area.to_string());
        }

        ("grid-column", _) => {
            if let separated_css_values_pat![Keyword(area)] = value.as_separated_slice()
                && area != "auto"
            {
                style.grid_column = GridPlacement::default();
                container_style.grid_column_start_name = Some(format!("{area}-start"));
                container_style.grid_column_end_name = Some(format!("{area}-end"));
            } else {
                let placement = parse_grid_placement(value)?;
                style.grid_column = placement;
                container_style.grid_column_start_name = None;
                container_style.grid_column_end_name = None;
            }
        }

        ("grid-row", _) => {
            style.grid_row = parse_grid_placement(value)?;
        }

        ("grid-column-start", _) => {
            if let Some(line) = parse_grid_line(value) {
                style.grid_column.start = Some(line);
                container_style.grid_column_start_name = None;
            } else if let separated_css_values_pat![Keyword(name)] = value.as_separated_slice() {
                container_style.grid_column_start_name = Some(name.to_string());
            } else {
                return None;
            }
        }

        ("grid-column-end", _) => {
            if let Some(line) = parse_grid_line_end(value) {
                style.grid_column.end = line;
                container_style.grid_column_end_name = None;
            } else if let separated_css_values_pat![Keyword(name)] = value.as_separated_slice() {
                container_style.grid_column_end_name = Some(name.to_string());
            } else {
                return None;
            }
        }

        ("grid-row-start", _) => {
            style.grid_row.start = Some(parse_grid_line(value)?);
        }

        ("grid-row-end", _) => {
            style.grid_row.end = parse_grid_line_end(value)?;
        }

        // `content` applies only to ::before / ::after pseudo-elements and is
        // resolved separately in build_pseudo_slot; on regular elements it is
        // accepted but has no visual effect.
        _ => return None,
    }
    Some(())
}
