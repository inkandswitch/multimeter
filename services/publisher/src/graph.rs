//! Sharp SVG graphs for published reports, reconstructed on the trusted side
//! from the saved measurements (benchmark-battery's PNGs come from job code).
//! From Autometer's `src/preview_graph.rs`.
use serde::Deserialize;
use std::fmt::Write as _;

#[derive(Deserialize)]
pub struct Measurements {
    commit: String,
    results: Vec<Measurement>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Measurement {
    Series {
        name: String,
        unit: String,
        points: Vec<u64>,
    },
    #[serde(other)]
    Other,
}

pub fn render(
    before: &Measurements,
    after: &Measurements,
    filename: &str,
    expanded: bool,
) -> Option<String> {
    let stem = filename
        .strip_suffix(".png")
        .or_else(|| filename.strip_suffix(".svg"))?;
    let find = |measurements: &Measurements| {
        measurements
            .results
            .iter()
            .filter_map(|result| match result {
                Measurement::Series { name, .. } if graph_filename(name) == stem => {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut names = find(before);
    names.extend(find(after));
    names.sort();
    names.dedup();
    // Sanitized filenames can collide. Never show the wrong benchmark's data.
    if names.len() != 1 {
        return None;
    }
    let name = &names[0];
    let get = |measurements: &Measurements| -> Option<(String, Vec<u64>)> {
        measurements.results.iter().find_map(|result| match result {
            Measurement::Series {
                name: candidate,
                unit,
                points,
            } if candidate == name => Some((unit.clone(), points.clone())),
            _ => None,
        })
    };
    let b = get(before);
    let a = get(after);
    let unit = b.as_ref().or(a.as_ref())?.0.as_str();
    if b.as_ref().zip(a.as_ref()).is_some_and(|(b, a)| b.0 != a.0) {
        return None;
    }
    let lines = [
        (
            "Before",
            before.commit.as_str(),
            "#0969da",
            b.as_ref().map(|r| r.1.as_slice()).unwrap_or_default(),
        ),
        (
            "After",
            after.commit.as_str(),
            "#bc4c00",
            a.as_ref().map(|r| r.1.as_slice()).unwrap_or_default(),
        ),
    ];
    let count = lines.iter().map(|line| line.3.len()).max().unwrap_or(0);
    if count == 0 {
        return None;
    }
    let max = lines
        .iter()
        .flat_map(|line| line.3)
        .copied()
        .max()
        .unwrap_or(0) as f64;
    let (scale, label) = if unit == "ns/step" || unit == "ns" {
        let (scale, suffix) = if max >= 1e9 {
            (1e9, "s")
        } else if max >= 1e6 {
            (1e6, "ms")
        } else if max >= 1e3 {
            (1e3, "µs")
        } else {
            (1.0, "ns")
        };
        (scale, format!("Time per step ({suffix})"))
    } else {
        (1.0, format!("Value ({unit})"))
    };
    let max = (max / scale).max(1.0);
    let (width, height, left, top, right, bottom, stroke) = if expanded {
        (1200.0, 640.0, 110.0, 75.0, 35.0, 80.0, 3.5)
    } else {
        (600.0, 260.0, 75.0, 45.0, 20.0, 50.0, 4.0)
    };
    let plot_width = width - left - right;
    let plot_height = height - top - bottom;
    let x = |index: usize| left + index as f64 / count.saturating_sub(1).max(1) as f64 * plot_width;
    let y = |value: f64| top + plot_height - value / max * plot_height;
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" aria-labelledby="title description">
<title id="title">{}</title><desc id="description">Before and after measurements. X axis: step (1-based). Y axis: {}.</desc>
<rect width="100%" height="100%" fill="white"/>
<g font-family="system-ui, sans-serif" font-size="{}" fill="#1f2328">
"##,
        escape(name),
        escape(&label),
        if expanded { 18 } else { 15 }
    );
    let ticks = if expanded { 5 } else { 2 };
    for i in 0..=ticks {
        let value = max * i as f64 / ticks as f64;
        let yy = y(value);
        writeln!(svg, r##"<line x1="{left}" y1="{yy:.2}" x2="{}" y2="{yy:.2}" stroke="#d1d9e0"/><text x="{}" y="{yy:.2}" dy="0.35em" text-anchor="end">{}</text>"##, width - right, left - 12.0, tick(value)).expect("writing to a String cannot fail");
    }
    let mut indices = (0..=ticks)
        .map(|i| (count - 1) * i / ticks)
        .collect::<Vec<_>>();
    indices.dedup();
    for index in indices {
        let xx = x(index);
        writeln!(svg, r##"<line x1="{xx:.2}" y1="{top}" x2="{xx:.2}" y2="{}" stroke="#e8ecf0"/><text x="{xx:.2}" y="{}" text-anchor="middle">{}</text>"##, height - bottom, height - bottom + 25.0, index + 1).expect("writing to a String cannot fail");
    }
    writeln!(
        svg,
        r##"<path d="M {left} {top} V {} H {}" fill="none" stroke="#57606a" stroke-width="1.5"/>
<text x="{}" y="{}" text-anchor="middle">Step (1-based)</text>
<text transform="translate(22 {}) rotate(-90)" text-anchor="middle">{}</text>"##,
        height - bottom,
        width - right,
        left + plot_width / 2.0,
        height - 10.0,
        top + plot_height / 2.0,
        escape(&label)
    )
    .expect("writing to a String cannot fail");
    for (idx, (legend, commit, color, values)) in lines.iter().enumerate() {
        if values.is_empty() {
            continue;
        }
        let dash = if idx == 1 {
            " stroke-dasharray=\"9 5\""
        } else {
            ""
        };
        let mut points = String::new();
        // Preserve local extrema while bounding SVG size for very long series.
        for index in plot_indices(values, if expanded { 1000 } else { 300 }) {
            write!(
                points,
                "{:.2},{:.2} ",
                x(index),
                y(values[index] as f64 / scale)
            )
            .expect("writing to a String cannot fail");
        }
        writeln!(svg, r#"<polyline fill="none" stroke="{color}" stroke-width="{stroke}" stroke-linejoin="round" stroke-linecap="round"{dash} points="{points}"/>"#).expect("writing to a String cannot fail");
        if values.len() == 1 {
            writeln!(
                svg,
                r#"<circle cx="{}" cy="{}" r="5" fill="{color}"/>"#,
                x(0),
                y(values[0] as f64 / scale)
            )
            .expect("writing to a String cannot fail");
        }
        let lx = left + idx as f64 * if expanded { 310.0 } else { 230.0 };
        let ly = if expanded { 30 } else { 20 };
        let legend = if expanded {
            format!(
                "{legend} ({})",
                escape(&commit.chars().take(12).collect::<String>())
            )
        } else {
            legend.to_string()
        };
        writeln!(svg, r#"<path d="M {lx} {ly} h 32" stroke="{color}" stroke-width="{stroke}"{dash}/><text x="{}" y="{ly}" dy="0.35em">{legend}</text>"#, lx + 42.0).expect("writing to a String cannot fail");
    }
    svg.push_str("</g></svg>");
    Some(svg)
}

fn graph_filename(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn tick(value: f64) -> String {
    if value >= 10_000.0 {
        format!("{value:.1e}")
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn plot_indices(values: &[u64], buckets: usize) -> Vec<usize> {
    if values.len() <= buckets * 2 {
        return (0..values.len()).collect();
    }
    let mut indices = vec![0];
    let size = values.len().div_ceil(buckets);
    for start in (0..values.len()).step_by(size) {
        let end = (start + size).min(values.len());
        let min = (start..end).min_by_key(|&i| values[i]).expect("writing to a String cannot fail");
        let max = (start..end).max_by_key(|&i| values[i]).expect("writing to a String cannot fail");
        indices.extend([min.min(max), min.max(max)]);
    }
    indices.push(values.len() - 1);
    indices.dedup();
    indices
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn measurements(name: &str, points: &[u64]) -> Measurements {
        serde_json::from_value(json!({"commit": "abc123", "results": [
            {"kind": "series", "name": name, "unit": "ns/step", "points": points},
            {"kind": "sampled", "name": "ignored"}
        ]}))
        .unwrap()
    }

    #[test]
    fn graph_has_bold_lines_labelled_axes_ticks_and_legend() {
        let before = measurements("typing/test", &[1_000_000, 2_000_000, 3_000_000]);
        let after = measurements("typing/test", &[2_000_000, 1_000_000]);
        let svg = render(&before, &after, "typing_test.png", true).unwrap();
        for expected in [
            "0 0 1200 640",
            "Time per step (ms)",
            "Step (1-based)",
            "Before (abc123)",
            "After (abc123)",
            "stroke-width=\"3.5\"",
            "stroke-dasharray",
            ">3</text>",
        ] {
            assert!(svg.contains(expected), "{expected}");
        }
        assert!(render(&before, &after, "missing.png", false).is_none());
    }

    #[test]
    fn handles_zero_single_empty_and_one_sided_series() {
        let zero = measurements("test", &[0]);
        let empty = measurements("test", &[]);
        let svg = render(&zero, &empty, "test.svg", false).unwrap();
        assert!(svg.contains("<circle"));
        assert!(!svg.contains("NaN"));
        assert!(!svg.contains("inf"));
        assert!(render(&empty, &zero, "test.svg", true).is_some());
        assert!(render(&empty, &empty, "test.svg", true).is_none());
    }

    #[test]
    fn escapes_labels_and_refuses_collisions_and_mismatched_units() {
        let before = measurements("<script>", &[1]);
        let mut after = measurements("<script>", &[1]);
        let svg = render(&before, &after, "_script_.svg", true).unwrap();
        assert!(svg.contains("&lt;script&gt;"));
        assert!(!svg.contains("<script>"));
        if let Measurement::Series { unit, .. } = &mut after.results[0] {
            *unit = "bytes".into();
        }
        assert!(render(&before, &after, "_script_.svg", true).is_none());
        let collision = measurements("_script_", &[1]);
        assert!(render(&before, &collision, "_script_.svg", true).is_none());
    }

    #[test]
    fn downsampling_preserves_spikes_endpoints_and_order() {
        let mut points = vec![100; 10_000];
        points[1234] = 1_000_000;
        points[4321] = 0;
        let indices = plot_indices(&points, 300);
        assert_eq!(indices[0], 0);
        assert_eq!(indices.last(), Some(&9999));
        assert!(indices.contains(&1234) && indices.contains(&4321));
        assert!(indices.len() <= 602);
        assert!(indices.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
