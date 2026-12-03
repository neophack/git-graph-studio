//! ASAM ASAP2 (`.a2l`, versions 1.5 / 1.6 / 1.7) ECU calibration & measurement parser.
//!
//! Comment-aware tokenizer supporting `/* ... */`, `// ...`, and quoted strings with
//! escapes. Extracts `PROJECT`, `MODULE`, `MEASUREMENT`, `CHARACTERISTIC`, `AXIS_PTS`,
//! `COMPU_METHOD`, and `RECORD_LAYOUT` blocks including `ECU_ADDRESS`, `PHYS_UNIT`,
//! `SYMBOL_LINK`, and conversion coefficients.

use serde::Serialize;

/// Maximum `.a2l` file size accepted (128 MiB).
pub const MAX_A2L_FILE: u64 = 128 * 1024 * 1024;

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct A2lDocument {
    pub format: String,
    pub asap2_version: String,
    pub project_name: String,
    pub module_name: String,
    pub file_bytes: u64,
    pub measurement_count: usize,
    pub characteristic_count: usize,
    pub axis_pts_count: usize,
    pub compu_method_count: usize,
    pub record_layout_count: usize,
    pub measurements: Vec<A2lMeasurement>,
    pub characteristics: Vec<A2lCharacteristic>,
    pub axis_pts: Vec<A2lAxisPts>,
    pub compu_methods: Vec<A2lCompuMethod>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct A2lMeasurement {
    pub name: String,
    pub description: String,
    pub data_type: String,
    pub conversion: String,
    pub lower_limit: f64,
    pub upper_limit: f64,
    pub ecu_address: Option<u64>,
    pub phys_unit: Option<String>,
    pub symbol_link: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct A2lCharacteristic {
    pub name: String,
    pub description: String,
    pub kind: String,
    pub address: u64,
    pub deposit: String,
    pub conversion: String,
    pub lower_limit: f64,
    pub upper_limit: f64,
    pub phys_unit: Option<String>,
    pub symbol_link: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct A2lAxisPts {
    pub name: String,
    pub description: String,
    pub address: u64,
    pub input_quantity: String,
    pub deposit: String,
    pub conversion: String,
    pub max_axis_points: u32,
    pub lower_limit: f64,
    pub upper_limit: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct A2lCompuMethod {
    pub name: String,
    pub description: String,
    pub conversion_type: String,
    pub format: String,
    pub unit: String,
    pub coeffs: Vec<f64>,
}

/// Parse an ASAM ASAP2 `.a2l` description file (v1.5 / v1.6 / v1.7).
pub fn parse_a2l(text: &str, file_bytes: u64) -> Result<A2lDocument, String> {
    let tokens = tokenize_a2l(text);
    if tokens.is_empty() {
        return Err("empty A2L file".to_string());
    }

    let mut asap2_version = String::new();
    let mut project_name = String::new();
    let mut module_name = String::new();
    let mut measurements = Vec::new();
    let mut characteristics = Vec::new();
    let mut axis_pts = Vec::new();
    let mut compu_methods = Vec::new();
    let mut record_layout_count = 0usize;

    let mut i = 0usize;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "ASAP2_VERSION" => {
                if i + 2 < tokens.len() {
                    asap2_version = format!("{}.{}", tokens[i + 1], tokens[i + 2]);
                    i += 3;
                    continue;
                }
            }
            "/begin" if i + 1 < tokens.len() => {
                let block = tokens[i + 1].as_str();
                match block {
                    "PROJECT" => {
                        if let Some(n) = tokens.get(i + 2) {
                            project_name = n.clone();
                        }
                        i += 2;
                        continue;
                    }
                    "MODULE" => {
                        if let Some(n) = tokens.get(i + 2) {
                            module_name = n.clone();
                        }
                        i += 2;
                        continue;
                    }
                    "MEASUREMENT" => {
                        let end = find_block_end(&tokens, i + 2, "MEASUREMENT");
                        if let Some(m) = parse_measurement(&tokens[i + 2..end]) {
                            measurements.push(m);
                        }
                        i = end;
                        continue;
                    }
                    "CHARACTERISTIC" => {
                        let end = find_block_end(&tokens, i + 2, "CHARACTERISTIC");
                        if let Some(c) = parse_characteristic(&tokens[i + 2..end]) {
                            characteristics.push(c);
                        }
                        i = end;
                        continue;
                    }
                    "AXIS_PTS" => {
                        let end = find_block_end(&tokens, i + 2, "AXIS_PTS");
                        if let Some(a) = parse_axis_pts(&tokens[i + 2..end]) {
                            axis_pts.push(a);
                        }
                        i = end;
                        continue;
                    }
                    "COMPU_METHOD" => {
                        let end = find_block_end(&tokens, i + 2, "COMPU_METHOD");
                        if let Some(cm) = parse_compu_method(&tokens[i + 2..end]) {
                            compu_methods.push(cm);
                        }
                        i = end;
                        continue;
                    }
                    "RECORD_LAYOUT" => {
                        record_layout_count += 1;
                        i = find_block_end(&tokens, i + 2, "RECORD_LAYOUT");
                        continue;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }

    Ok(A2lDocument {
        format: "a2l".to_owned(),
        asap2_version: if asap2_version.is_empty() {
            "1.6".to_owned()
        } else {
            asap2_version
        },
        project_name,
        module_name,
        file_bytes,
        measurement_count: measurements.len(),
        characteristic_count: characteristics.len(),
        axis_pts_count: axis_pts.len(),
        compu_method_count: compu_methods.len(),
        record_layout_count,
        measurements,
        characteristics,
        axis_pts,
        compu_methods,
    })
}

fn find_block_end(tokens: &[String], start: usize, block_name: &str) -> usize {
    let mut depth = 1usize;
    let mut i = start;
    while i < tokens.len() {
        if tokens[i] == "/begin" {
            depth += 1;
            i += 2;
            continue;
        }
        if tokens[i] == "/end" {
            depth = depth.saturating_sub(1);
            if depth == 0 && tokens.get(i + 1).map(String::as_str) == Some(block_name) {
                return i;
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    tokens.len()
}

fn parse_measurement(body: &[String]) -> Option<A2lMeasurement> {
    if body.len() < 8 {
        return None;
    }
    let name = body[0].clone();
    let description = body[1].clone();
    let data_type = body[2].clone();
    let conversion = body[3].clone();
    let lower_limit = body[6].parse::<f64>().unwrap_or(0.0);
    let upper_limit = body[7].parse::<f64>().unwrap_or(0.0);

    let mut ecu_address = None;
    let mut phys_unit = None;
    let mut symbol_link = None;
    let mut i = 8usize;
    while i < body.len() {
        match body[i].as_str() {
            "ECU_ADDRESS" if i + 1 < body.len() => {
                ecu_address = parse_a2l_u64(&body[i + 1]);
                i += 2;
            }
            "PHYS_UNIT" if i + 1 < body.len() => {
                phys_unit = Some(body[i + 1].clone());
                i += 2;
            }
            "SYMBOL_LINK" if i + 1 < body.len() => {
                symbol_link = Some(body[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    Some(A2lMeasurement {
        name,
        description,
        data_type,
        conversion,
        lower_limit,
        upper_limit,
        ecu_address,
        phys_unit,
        symbol_link,
    })
}

fn parse_characteristic(body: &[String]) -> Option<A2lCharacteristic> {
    if body.len() < 9 {
        return None;
    }
    let name = body[0].clone();
    let description = body[1].clone();
    let kind = body[2].clone();
    let address = parse_a2l_u64(&body[3]).unwrap_or(0);
    let deposit = body[4].clone();
    let conversion = body[6].clone();
    let lower_limit = body[7].parse::<f64>().unwrap_or(0.0);
    let upper_limit = body[8].parse::<f64>().unwrap_or(0.0);

    let mut phys_unit = None;
    let mut symbol_link = None;
    let mut i = 9usize;
    while i < body.len() {
        match body[i].as_str() {
            "PHYS_UNIT" if i + 1 < body.len() => {
                phys_unit = Some(body[i + 1].clone());
                i += 2;
            }
            "SYMBOL_LINK" if i + 1 < body.len() => {
                symbol_link = Some(body[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    Some(A2lCharacteristic {
        name,
        description,
        kind,
        address,
        deposit,
        conversion,
        lower_limit,
        upper_limit,
        phys_unit,
        symbol_link,
    })
}

fn parse_axis_pts(body: &[String]) -> Option<A2lAxisPts> {
    if body.len() < 10 {
        return None;
    }
    Some(A2lAxisPts {
        name: body[0].clone(),
        description: body[1].clone(),
        address: parse_a2l_u64(&body[2]).unwrap_or(0),
        input_quantity: body[3].clone(),
        deposit: body[4].clone(),
        conversion: body[6].clone(),
        max_axis_points: body[7].parse::<u32>().unwrap_or(0),
        lower_limit: body[8].parse::<f64>().unwrap_or(0.0),
        upper_limit: body[9].parse::<f64>().unwrap_or(0.0),
    })
}

fn parse_compu_method(body: &[String]) -> Option<A2lCompuMethod> {
    if body.len() < 5 {
        return None;
    }
    let mut coeffs = Vec::new();
    let mut i = 5usize;
    while i < body.len() {
        if body[i] == "COEFFS" && i + 6 < body.len() {
            for k in 1..=6 {
                if let Ok(v) = body[i + k].parse::<f64>() {
                    coeffs.push(v);
                }
            }
            i += 7;
        } else if body[i] == "COEFFS_LINEAR" && i + 2 < body.len() {
            for k in 1..=2 {
                if let Ok(v) = body[i + k].parse::<f64>() {
                    coeffs.push(v);
                }
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Some(A2lCompuMethod {
        name: body[0].clone(),
        description: body[1].clone(),
        conversion_type: body[2].clone(),
        format: body[3].clone(),
        unit: body[4].clone(),
        coeffs,
    })
}

fn parse_a2l_u64(s: &str) -> Option<u64> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        t.parse::<u64>().ok()
    }
}

fn tokenize_a2l(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `// ...`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Quoted string `"..."`
        if b == b'"' {
            i += 1;
            let mut s = String::new();
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    s.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == b'"' {
                    if i + 1 < len && bytes[i + 1] == b'"' {
                        s.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = text[i..].chars().next().unwrap_or(' ');
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            out.push(s);
            continue;
        }
        // Plain token
        let start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'"' {
            if bytes[i] == b'/' && i + 1 < len && (bytes[i + 1] == b'*' || bytes[i + 1] == b'/') {
                break;
            }
            i += 1;
        }
        if i > start {
            out.push(text[start..i].to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_asap2_v17_module_measurements_and_characteristics() {
        let a2l = r#"
ASAP2_VERSION 1 71
/begin PROJECT DemoEcu "Motor Control"
  /begin MODULE MainEcu "MCU"
    /begin MEASUREMENT MotorRpm "Motor speed"
      UWORD CM_RPM 0 0 0 10000
      ECU_ADDRESS 0x20001000
      PHYS_UNIT "rpm"
      SYMBOL_LINK "g_motor_rpm" 0
    /end MEASUREMENT
    /begin CHARACTERISTIC KpGain "PID Kp"
      VALUE 0x08040000 RL_F32 0 CM_IDENT 0.0 100.0
      PHYS_UNIT "Nm/rad"
      SYMBOL_LINK "k_pid_kp" 0
    /end CHARACTERISTIC
    /begin COMPU_METHOD CM_RPM "RPM scaling"
      LINEAR "%6.1" "rpm"
      COEFFS_LINEAR 0.25 0.0
    /end COMPU_METHOD
  /end MODULE
/end PROJECT
"#;
        let doc = parse_a2l(a2l, a2l.len() as u64).unwrap();
        assert_eq!(doc.asap2_version, "1.71");
        assert_eq!(doc.project_name, "DemoEcu");
        assert_eq!(doc.module_name, "MainEcu");
        assert_eq!(doc.measurement_count, 1);
        assert_eq!(doc.measurements[0].ecu_address, Some(0x2000_1000));
        assert_eq!(doc.measurements[0].symbol_link.as_deref(), Some("g_motor_rpm"));
        assert_eq!(doc.characteristic_count, 1);
        assert_eq!(doc.characteristics[0].address, 0x0804_0000);
        assert_eq!(doc.compu_method_count, 1);
        assert_eq!(doc.compu_methods[0].coeffs, vec![0.25, 0.0]);
    }
}
