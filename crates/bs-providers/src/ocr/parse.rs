use serde_json::Value;

use super::{OcrLine, OcrQuad, ProviderError, RemoteOcrContext, point};

pub(super) fn array(value: &Value) -> Result<&[Value], ProviderError> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(ProviderError::malformed)
}

pub(super) fn text(value: &Value) -> Result<&str, ProviderError> {
    value.as_str().ok_or_else(ProviderError::malformed)
}

pub(super) fn code(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

pub(super) fn confidence(value: &Value, scale: f64) -> Option<f32> {
    value
        .as_f64()
        .map(|value| (value / scale).clamp(0.0, 1.0) as f32)
}

pub(super) fn line(text: &str, bounds: OcrQuad, confidence: Option<f32>) -> OcrLine {
    OcrLine {
        text: text.into(),
        bounds,
        confidence,
    }
}

fn number(value: &Value) -> Result<f64, ProviderError> {
    value
        .as_f64()
        .filter(|v| v.is_finite())
        .ok_or_else(ProviderError::malformed)
}

pub(super) fn rectangle(value: &Value, [x, y, w, h]: [&str; 4]) -> Result<OcrQuad, ProviderError> {
    let (x, y, w, h) = (
        number(&value[x])?,
        number(&value[y])?,
        number(&value[w])?,
        number(&value[h])?,
    );
    if w <= 0.0 || h <= 0.0 || !(x + w).is_finite() || !(y + h).is_finite() {
        return Err(ProviderError::malformed());
    }
    Ok(OcrQuad::from_rect(x, y, w, h))
}

pub(super) fn polygon(
    value: &Value,
    x: &str,
    y: &str,
    omit_zero: bool,
) -> Result<OcrQuad, ProviderError> {
    let values = array(value)?;
    let coordinates = |index| {
        let v: &Value = values
            .get(index)
            .filter(|v: &&Value| v.is_object())
            .ok_or_else(ProviderError::malformed)?;
        let axis = |name| match v.get(name) {
            None if omit_zero => Ok(0.0),
            _ => number(&v[name]),
        };
        point(axis(x)?, axis(y)?)
    };
    Ok(OcrQuad {
        estimated: false,
        points: [
            coordinates(0)?,
            coordinates(1)?,
            coordinates(2)?,
            coordinates(3)?,
        ],
    })
}

pub(super) fn vendor_failure(provider: &str, code: Option<&str>) -> ProviderError {
    match code {
        Some(
            "Unauthorized"
            | "InvalidAccessKeyId"
            | "InvalidAccessKeyId.NotFound"
            | "SignatureDoesNotMatch"
            | "AuthFailure"
            | "AuthFailure.SignatureFailure"
            | "AuthFailure.SecretIdNotFound"
            | "AuthFailure.InvalidAuthorization"
            | "NoPermission"
            | "noPermission"
            | "InvalidSignature"
            | "AccessDenied"
            | "Forbidden"
            | "PERMISSION_DENIED"
            | "UNAUTHENTICATED"
            | "108"
            | "110"
            | "202"
            | "203"
            | "205",
        ) => ProviderError::Unauthorized(format!("{provider} OCR 认证失败，请检查凭据和服务权限")),
        Some(
            "RequestLimitExceeded"
            | "Throttling"
            | "TooManyRequests"
            | "RESOURCE_EXHAUSTED"
            | "401"
            | "411"
            | "412",
        ) => ProviderError::RateLimited(format!("{provider} OCR 请求过于频繁或额度不足")),
        Some("1004") => {
            ProviderError::PayloadTooLarge("图片超过 OCR 服务大小限制，请裁剪后重试".into())
        }
        _ => ProviderError::Upstream(
            502,
            format!("{provider} OCR 无法完成识别，请检查图片和服务配置"),
        ),
    }
}

fn fallback_lines(text: &str, context: &RemoteOcrContext<'_>) -> Vec<OcrLine> {
    let rows: Vec<_> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let height = f64::from(context.image_height) / rows.len().max(1) as f64;
    rows.into_iter()
        .enumerate()
        .map(|(i, row)| {
            line(
                row,
                OcrQuad {
                    estimated: true,
                    ..OcrQuad::from_rect(
                        0.0,
                        height * i as f64,
                        f64::from(context.image_width),
                        height,
                    )
                },
                None,
            )
        })
        .collect()
}

pub(super) fn vision_lines(
    json: &Value,
    context: &RemoteOcrContext<'_>,
) -> Result<Vec<OcrLine>, ProviderError> {
    let choice = &json["choices"][0];
    match choice["finish_reason"].as_str() {
        Some("stop") => (),
        None if choice["finish_reason"].is_null() => (),
        Some("length") => {
            return Err(ProviderError::PayloadTooLarge(
                "识别结果过长，请裁剪图片后重试".into(),
            ));
        }
        Some("content_filter") => {
            return Err(ProviderError::Validation("图片内容被视觉服务过滤".into()));
        }
        _ => {
            return Err(ProviderError::Upstream(
                502,
                "视觉服务未完整返回识别结果".into(),
            ));
        }
    }
    let content = &choice["message"]["content"];
    let decoded;
    let structured = if let Some(raw) = content.as_str() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ProviderError::malformed());
        }
        let cleaned = trimmed
            .strip_prefix("```json")
            .and_then(|s| s.strip_suffix("```"))
            .unwrap_or(trimmed)
            .trim();
        if cleaned.starts_with(['{', '[']) {
            match serde_json::from_str::<Value>(cleaned) {
                Ok(value) if value.get("lines").is_some() || value.is_array() => {
                    decoded = value;
                    &decoded
                }
                _ => return Ok(fallback_lines(raw, context)),
            }
        } else {
            return Ok(fallback_lines(raw, context));
        }
    } else {
        content
    };
    let lines = array(structured.get("lines").unwrap_or(structured))?;
    lines
        .iter()
        .map(|item| {
            let bounds = if let Some(points) = item
                .get("points")
                .or_else(|| item.get("bounds").and_then(|bounds| bounds.get("points")))
            {
                polygon(points, "x", "y", false)?
            } else {
                rectangle(&item["bounds"], ["x", "y", "width", "height"])?
            };
            Ok(line(
                text(&item["text"])?,
                bounds,
                confidence(&item["confidence"], 1.0),
            ))
        })
        .collect()
}

pub(super) fn youdao_lines(json: &Value) -> Result<Vec<OcrLine>, ProviderError> {
    let result = json.get("Result").unwrap_or(json);
    if code(&json["errorCode"]).as_deref() != Some("0") {
        return Err(vendor_failure("有道", code(&json["errorCode"]).as_deref()));
    }
    let mut output = Vec::new();
    for region in array(&result["regions"])? {
        for item in array(&region["lines"])? {
            let coordinates = text(&item["boundingBox"])?
                .split(',')
                .map(|part| part.trim().parse::<f64>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ProviderError::malformed())?;
            let [x1, y1, x2, y2, x3, y3, x4, y4] = *coordinates.as_slice() else {
                return Err(ProviderError::malformed());
            };
            output.push(line(
                text(&item["text"])?,
                OcrQuad {
                    estimated: false,
                    points: [
                        point(x1, y1)?,
                        point(x2, y2)?,
                        point(x3, y3)?,
                        point(x4, y4)?,
                    ],
                },
                None,
            ));
        }
    }
    Ok(output)
}

pub(super) fn google_lines(
    json: &Value,
    c: &RemoteOcrContext<'_>,
) -> Result<Vec<OcrLine>, ProviderError> {
    let response = &json["responses"][0];
    for error in [&json["error"], &response["error"]] {
        if error.is_object() {
            return Err(vendor_failure(
                "Google Vision",
                code(&error["status"]).as_deref(),
            ));
        }
    }
    if !response.is_object() {
        return Err(ProviderError::malformed());
    }
    let mut lines = Vec::new();
    for page in response["fullTextAnnotation"]["pages"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for block in array(&page["blocks"])? {
            for paragraph in array(&block["paragraphs"])? {
                google_paragraph(paragraph, c, &mut lines)?;
            }
        }
    }
    if !lines.is_empty() {
        return Ok(lines);
    }
    if let Some(items) = response["textAnnotations"].as_array() {
        let mut words = items
            .iter()
            .skip(1)
            .map(|word| {
                Ok(line(
                    text(&word["description"])?,
                    google_box(&word["boundingPoly"], c)?,
                    None,
                ))
            })
            .collect::<Result<Vec<_>, ProviderError>>()?;
        // The aggregate annotation is first. Flat word annotations are already in reading order.
        if words.is_empty() {
            if let Some(item) = items.first() {
                let text = text(&item["description"])?;
                if !text.contains('\n')
                    && let Ok(bounds) = google_box(&item["boundingPoly"], c)
                {
                    return Ok(vec![line(text, bounds, None)]);
                }
                return Ok(fallback_lines(text, c));
            }
        } else {
            let mut row = Vec::<OcrLine>::new();
            for word in words.drain(..) {
                if let (Some(first), Some(prev)) = (row.first(), row.last()) {
                    let (_, t, _, h) = first.bounds.bounding_rect();
                    let (px, _, pw, _) = prev.bounds.bounding_rect();
                    let (x, y, _, height) = word.bounds.bounding_rect();
                    if (t + h / 2.0 - y - height / 2.0).abs() > h.max(1.0) / 2.0
                        || x < px
                        || x - px - pw > 3.0 * h.max(1.0)
                    {
                        flush_words(&mut row, &mut lines);
                    }
                }
                row.push(word);
            }
            flush_words(&mut row, &mut lines);
            return Ok(lines);
        }
    }
    Ok(response["fullTextAnnotation"]["text"]
        .as_str()
        .map_or(lines, |text| fallback_lines(text, c)))
}

fn flush_words(row: &mut Vec<OcrLine>, output: &mut Vec<OcrLine>) {
    let quads = row.iter().map(|item| item.bounds).collect::<Vec<_>>();
    if let Some(bounds) = OcrQuad::enclosing(&quads) {
        let text = row
            .iter()
            .map(|word| word.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        output.push(line(&text, bounds, None));
    }
    row.clear();
}

fn google_box(value: &Value, c: &RemoteOcrContext<'_>) -> Result<OcrQuad, ProviderError> {
    if value["vertices"].is_array() {
        polygon(&value["vertices"], "x", "y", true)
    } else {
        let mut bounds = polygon(&value["normalizedVertices"], "x", "y", true)?;
        for p in &mut bounds.points {
            p.x *= f64::from(c.image_width);
            p.y *= f64::from(c.image_height);
        }
        Ok(bounds)
    }
}

#[derive(Default)]
struct GoogleRow {
    text: String,
    boxes: Vec<OcrQuad>,
}

impl GoogleRow {
    fn flush(&mut self, lines: &mut Vec<OcrLine>) -> Result<(), ProviderError> {
        let text = self.text.trim();
        if !text.is_empty() {
            let bounds = OcrQuad::enclosing(&self.boxes).ok_or_else(ProviderError::malformed)?;
            lines.push(line(text, bounds, None));
        }
        self.text.clear();
        self.boxes.clear();
        Ok(())
    }

    fn detected_break(
        &mut self,
        kind: &Value,
        lines: &mut Vec<OcrLine>,
    ) -> Result<(), ProviderError> {
        match kind.as_str() {
            Some("SPACE" | "SURE_SPACE") => self.text.push(' '),
            Some("LINE_BREAK" | "EOL_SURE_SPACE" | "HYPHEN") => {
                if kind == "HYPHEN" {
                    self.text.push('-');
                }
                self.flush(lines)?;
            }
            _ => (),
        }
        Ok(())
    }
}

fn google_paragraph(
    paragraph: &Value,
    c: &RemoteOcrContext<'_>,
    lines: &mut Vec<OcrLine>,
) -> Result<(), ProviderError> {
    let mut row = GoogleRow::default();
    for word in array(&paragraph["words"])? {
        for symbol in array(&word["symbols"])? {
            let detected = &symbol["property"]["detectedBreak"];
            let prefix = detected["isPrefix"] == true;
            if prefix {
                row.detected_break(&detected["type"], lines)?;
            }
            row.text.push_str(text(&symbol["text"])?);
            row.boxes.push(google_box(
                symbol.get("boundingBox").unwrap_or(&word["boundingBox"]),
                c,
            )?);
            if !prefix {
                row.detected_break(&detected["type"], lines)?;
            }
        }
    }
    row.flush(lines)
}

pub(super) fn space_lines(
    json: &Value,
    context: &RemoteOcrContext<'_>,
) -> Result<Vec<OcrLine>, ProviderError> {
    if json["IsErroredOnProcessing"] == true
        || matches!(code(&json["OCRExitCode"]).as_deref(), Some("3" | "4"))
    {
        return Err(vendor_failure("OCR.space", None));
    }
    let mut output = Vec::new();
    for page in array(&json["ParsedResults"])? {
        if matches!(
            code(&page["FileParseExitCode"]).as_deref(),
            Some("0" | "-10" | "-20" | "-30" | "-99")
        ) {
            return Err(vendor_failure("OCR.space", None));
        }
        let rows = page["TextOverlay"]["Lines"]
            .as_array()
            .filter(|rows| !rows.is_empty());
        let Some(rows) = rows else {
            output.extend(fallback_lines(
                page["ParsedText"].as_str().unwrap_or_default(),
                context,
            ));
            continue;
        };
        for (i, item) in rows.iter().enumerate() {
            let words = array(&item["Words"])?
                .iter()
                .map(|word| rectangle(word, ["Left", "Top", "Width", "Height"]))
                .collect::<Result<Vec<_>, _>>()?;
            let bounds = OcrQuad::enclosing(&words).unwrap_or_else(|| {
                let height = f64::from(context.image_height) / rows.len() as f64;
                OcrQuad::from_rect(
                    0.0,
                    height * i as f64,
                    f64::from(context.image_width),
                    height,
                )
            });
            output.push(line(text(&item["LineText"])?, bounds, None));
        }
    }
    Ok(output)
}
