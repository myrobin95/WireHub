use crate::{DataType, Value};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScalingMethod {
    #[default]
    Linear,
    SquareRoot,
}

impl ScalingMethod {
    fn is_linear(&self) -> bool {
        *self == Self::Linear
    }
}

fn default_output_type() -> DataType {
    DataType::Double
}

fn is_default_output_type(kind: &DataType) -> bool {
    *kind == default_output_type()
}

/// Mapping between device values and engineering units. Clamping applies only to reads.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinearScaling {
    #[serde(default, skip_serializing_if = "ScalingMethod::is_linear")]
    pub method: ScalingMethod,
    #[serde(
        default = "default_output_type",
        skip_serializing_if = "is_default_output_type"
    )]
    pub output_type: DataType,
    pub raw_low: f64,
    pub raw_high: f64,
    pub engineering_low: f64,
    pub engineering_high: f64,
    #[serde(default)]
    pub clamp_low: bool,
    #[serde(default)]
    pub clamp_high: bool,
}

// Beyond this range, adjacent 64-bit integers cannot be distinguished by a Double.
const EXACT_INTEGER_LIMIT: i64 = 1_i64 << 53;

impl LinearScaling {
    pub fn validate(&self, raw_type: DataType) -> Result<()> {
        self.validate_raw_range(raw_type)?;
        self.published_range()?;
        Ok(())
    }

    fn validate_raw_range(&self, raw_type: DataType) -> Result<()> {
        ensure!(
            self.raw_low.is_finite()
                && self.raw_high.is_finite()
                && self.raw_low < self.raw_high
                && (self.raw_high - self.raw_low).is_finite(),
            "原始量程下限必须小于上限，且端点和跨度均为有限数值"
        );
        if let Some((minimum, maximum)) = integer_bounds(raw_type) {
            ensure!(
                (minimum..=maximum).contains(&self.raw_low)
                    && (minimum..=maximum).contains(&self.raw_high)
                    && self.raw_low.fract() == 0.
                    && self.raw_high.fract() == 0.,
                "原始量程必须是 {raw_type:?} 可精确处理的整数范围"
            );
        } else {
            match raw_type {
                DataType::Double => {}
                DataType::Float => ensure!(
                    (self.raw_low as f32).is_finite()
                        && (self.raw_high as f32).is_finite()
                        && (self.raw_low as f32) < self.raw_high as f32,
                    "原始量程超出 Float 精度或范围"
                ),
                _ => bail!("只有数值 Tag 支持工程量换算"),
            }
        }
        Ok(())
    }

    /// Engineering endpoints after conversion to the configured published type.
    /// Clients can write these exact endpoints back to reach the corresponding raw limits.
    pub fn published_range(&self) -> Result<(f64, f64)> {
        let (low, high) = (self.engineering_low, self.engineering_high);
        ensure!(
            low.is_finite() && high.is_finite() && low < high && (high - low).is_finite(),
            "工程量程下限必须小于上限，且端点和跨度均为有限数值"
        );
        if let Some((minimum, maximum)) = integer_bounds(self.output_type) {
            ensure!(
                low >= minimum && high <= maximum,
                "工程量程超出 {:?} 的精确范围",
                self.output_type
            );
        }
        let low = value_number(&numeric_value(low, self.output_type)?)?;
        let high = value_number(&numeric_value(high, self.output_type)?)?;
        ensure!(low < high, "输出类型精度不足，工程量程的两个端点转换后相同");
        Ok((low, high))
    }

    pub(crate) fn engineering_value(&self, raw: &Value) -> Result<Value> {
        let raw = value_number(raw).context("原始值无法换算")?;
        let engineering = if raw == self.raw_low || (self.clamp_low && raw < self.raw_low) {
            self.engineering_low
        } else if raw == self.raw_high || (self.clamp_high && raw > self.raw_high) {
            self.engineering_high
        } else {
            let fraction = (raw - self.raw_low) / (self.raw_high - self.raw_low);
            let fraction = match self.method {
                ScalingMethod::Linear => fraction,
                ScalingMethod::SquareRoot => {
                    ensure!(raw >= self.raw_low, "平方根换算的原始值低于量程下限");
                    fraction.sqrt()
                }
            };
            (self.engineering_high - self.engineering_low).mul_add(fraction, self.engineering_low)
        };
        numeric_value(engineering, self.output_type).context("工程量换算结果超出输出类型范围")
    }

    pub(crate) fn device_value(&self, engineering: &Value, raw_type: DataType) -> Result<Value> {
        self.validate_raw_range(raw_type)?;
        let engineering = value_number(engineering).context("工程量写入值无法换算")?;
        let (published_low, published_high) = self.published_range()?;
        ensure!(
            (published_low..=published_high).contains(&engineering),
            "写入值超出工程量程（{} 至 {}）",
            published_low,
            published_high
        );
        // Float and integer output types may round the endpoints outwards.
        let raw = if engineering == published_low {
            self.raw_low
        } else if engineering == published_high {
            self.raw_high
        } else {
            let fraction = (engineering - self.engineering_low)
                / (self.engineering_high - self.engineering_low);
            let fraction = match self.method {
                ScalingMethod::Linear => fraction,
                ScalingMethod::SquareRoot => fraction * fraction,
            };
            // Limit floating-point endpoint drift before rounding to a device register.
            (self.raw_high - self.raw_low)
                .mul_add(fraction, self.raw_low)
                .clamp(self.raw_low, self.raw_high)
        };
        numeric_value(raw, raw_type).context("反算结果超出原始类型范围")
    }
}

fn numeric_value(number: f64, kind: DataType) -> Result<Value> {
    ensure!(number.is_finite(), "数值不是有限数值");
    let number = if let Some((minimum, maximum)) = integer_bounds(kind) {
        let rounded = number.round();
        ensure!(
            (minimum..=maximum).contains(&rounded),
            "整数值超出 {kind:?} 的精确范围"
        );
        rounded
    } else {
        number
    };
    let value = match kind {
        DataType::Int16 => Value::Int16(number as i16),
        DataType::UInt16 => Value::UInt16(number as u16),
        DataType::Int32 => Value::Int32(number as i32),
        DataType::UInt32 => Value::UInt32(number as u32),
        DataType::Int64 => Value::Int64(number as i64),
        DataType::UInt64 => Value::UInt64(number as u64),
        DataType::Float => Value::Float(number as f32),
        DataType::Double => Value::Double(number),
        _ => bail!("只有数值 Tag 支持工程量换算"),
    };
    ensure!(value.is_finite(), "数值超出 {kind:?} 范围");
    Ok(value)
}

fn integer_bounds(kind: DataType) -> Option<(f64, f64)> {
    Some(match kind {
        DataType::Int16 => (f64::from(i16::MIN), f64::from(i16::MAX)),
        DataType::UInt16 => (0., f64::from(u16::MAX)),
        DataType::Int32 => (f64::from(i32::MIN), f64::from(i32::MAX)),
        DataType::UInt32 => (0., f64::from(u32::MAX)),
        DataType::Int64 => (-EXACT_INTEGER_LIMIT as f64, EXACT_INTEGER_LIMIT as f64),
        DataType::UInt64 => (0., EXACT_INTEGER_LIMIT as f64),
        _ => return None,
    })
}

fn value_number(value: &Value) -> Result<f64> {
    let number = match *value {
        Value::Int16(value) => f64::from(value),
        Value::UInt16(value) => f64::from(value),
        Value::Int32(value) => f64::from(value),
        Value::UInt32(value) => f64::from(value),
        Value::Int64(value) if (-EXACT_INTEGER_LIMIT..=EXACT_INTEGER_LIMIT).contains(&value) => {
            value as f64
        }
        Value::UInt64(value) if value <= EXACT_INTEGER_LIMIT as u64 => value as f64,
        Value::Int64(_) | Value::UInt64(_) => bail!("整数值超出 Double 的精确范围"),
        Value::Float(value) => f64::from(value),
        Value::Double(value) => value,
        _ => bail!("只有数值 Tag 支持工程量换算"),
    };
    ensure!(number.is_finite(), "数值不是有限数值");
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping() -> LinearScaling {
        LinearScaling {
            method: ScalingMethod::Linear,
            output_type: DataType::Double,
            raw_low: 0.,
            raw_high: 100.,
            engineering_low: 0.,
            engineering_high: 10.,
            clamp_low: false,
            clamp_high: true,
        }
    }

    #[test]
    fn clamps_each_end_independently_and_rejects_out_of_range_writes() -> Result<()> {
        let scale = mapping();
        scale.validate(DataType::Int16)?;
        assert_eq!(
            scale.engineering_value(&Value::Int16(-50))?,
            Value::Double(-5.)
        );
        assert_eq!(
            scale.engineering_value(&Value::Int16(150))?,
            Value::Double(10.)
        );
        assert_eq!(
            scale.device_value(&Value::Double(10.), DataType::Int16)?,
            Value::Int16(100)
        );
        assert!(
            scale
                .device_value(&Value::Double(-1.), DataType::Int16)
                .is_err()
        );
        assert!(
            scale
                .device_value(&Value::Double(11.), DataType::Int16)
                .is_err()
        );
        assert!(scale.engineering_value(&Value::Double(f64::NAN)).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_ranges_and_integer_precision_loss() {
        let mut scale = mapping();
        assert!(scale.validate(DataType::Bool).is_err());
        scale.raw_low = 0.1;
        assert!(scale.validate(DataType::UInt32).is_err());
        scale.raw_low = 100.;
        assert!(scale.validate(DataType::Double).is_err());
        assert!(
            mapping()
                .engineering_value(&Value::UInt64((1_u64 << 53) + 1))
                .is_err()
        );
    }

    fn tag_with_scaling(raw_type: DataType, scaling: LinearScaling) -> crate::Tag {
        let mut tag = crate::Tag::new(
            "测量值".into(),
            "0".into(),
            raw_type,
            crate::Access::ReadWrite,
        );
        tag.scaling = Some(scaling);
        tag
    }

    #[test]
    fn square_root_respects_independent_clamps_and_inverts_positive_curve() -> Result<()> {
        let mut scale = LinearScaling {
            method: ScalingMethod::SquareRoot,
            raw_low: 100.,
            raw_high: 500.,
            engineering_low: -20.,
            engineering_high: 20.,
            clamp_high: false,
            ..mapping()
        };
        assert!(scale.engineering_value(&Value::Int16(99)).is_err());
        assert_eq!(
            scale.engineering_value(&Value::Int16(200))?,
            Value::Double(0.)
        );
        assert_eq!(
            scale.engineering_value(&Value::Int16(1000))?,
            Value::Double(40.)
        );
        scale.clamp_high = true;
        assert!(scale.engineering_value(&Value::Int16(99)).is_err());
        assert_eq!(
            scale.engineering_value(&Value::Int16(1000))?,
            Value::Double(20.)
        );
        scale.clamp_low = true;
        assert_eq!(
            scale.engineering_value(&Value::Int16(99))?,
            Value::Double(-20.)
        );
        let tag = tag_with_scaling(DataType::Int16, scale);
        assert_eq!(
            tag.device_write_value(Value::Double(0.))?,
            Value::Int16(200)
        );
        assert!(tag.device_write_value(Value::Double(-20.01)).is_err());
        Ok(())
    }

    #[test]
    fn typed_outputs_round_without_saturation_and_define_writeback_bounds() -> Result<()> {
        let scale = LinearScaling {
            output_type: DataType::Int16,
            engineering_low: -1.5,
            engineering_high: 2.5,
            ..mapping()
        };
        scale.validate(DataType::Int16)?;
        let tag = tag_with_scaling(DataType::Int16, scale);
        assert_eq!(tag.published_data_type(), DataType::Int16);
        assert_eq!(scale.engineering_value(&Value::Int16(50))?, Value::Int16(1));
        assert_eq!(tag.device_write_value(Value::Int16(-2))?, Value::Int16(0));
        assert_eq!(tag.device_write_value(Value::Int16(3))?, Value::Int16(100));
        assert!(tag.device_write_value(Value::Double(1.)).is_err());
        assert!(tag.device_write_value(Value::Int16(4)).is_err());
        let overflow = LinearScaling {
            output_type: DataType::UInt16,
            ..mapping()
        };
        assert!(overflow.engineering_value(&Value::Int16(-150)).is_err());
        assert!(
            LinearScaling {
                output_type: DataType::Bool,
                ..mapping()
            }
            .validate(DataType::Int16)
            .is_err()
        );
        assert!(
            LinearScaling {
                output_type: DataType::Int16,
                engineering_high: 0.1,
                ..mapping()
            }
            .validate(DataType::Int16)
            .is_err()
        );
        assert!(
            LinearScaling {
                output_type: DataType::UInt64,
                engineering_high: ((1u64 << 53) + 2) as f64,
                ..mapping()
            }
            .validate(DataType::Int16)
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn float_writeback_accepts_exact_values_published_at_both_endpoints() -> Result<()> {
        let scale = LinearScaling {
            output_type: DataType::Float,
            engineering_low: 0.7,
            engineering_high: 0.8,
            ..mapping()
        };
        let tag = tag_with_scaling(DataType::Int16, scale);
        for (raw, expected) in [(0, 0.7), (100, 0.8)] {
            let published = scale.engineering_value(&Value::Int16(raw))?;
            assert_eq!(published, Value::Float(expected));
            assert_eq!(tag.device_write_value(published)?, Value::Int16(raw));
        }
        assert!(
            tag.device_write_value(Value::Float(0.7f32.next_down()))
                .is_err()
        );
        assert!(
            tag.device_write_value(Value::Float(0.8f32.next_up()))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn defaults_round_trip_legacy_project_scaling_shape() -> Result<()> {
        let legacy = serde_json::json!({
            "raw_low": 0.0, "raw_high": 100.0,
            "engineering_low": 0.0, "engineering_high": 10.0,
            "clamp_low": false, "clamp_high": true
        });
        let scale: LinearScaling = serde_json::from_value(legacy.clone())?;
        assert_eq!(scale.method, ScalingMethod::Linear);
        assert_eq!(scale.output_type, DataType::Double);
        assert_eq!(serde_json::to_value(scale)?, legacy);
        assert_eq!(
            serde_json::to_value(ScalingMethod::SquareRoot)?,
            "square_root"
        );
        Ok(())
    }
}
