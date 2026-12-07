use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FieldConfig {
    pub p: u64,
    pub modulus: Vec<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tower: bool,
}

impl FieldConfig {
    pub(crate) fn degree(&self) -> usize {
        self.modulus.len().saturating_sub(1)
    }

    pub(crate) fn name(&self) -> String {
        let degree = self.degree();
        if degree == 1 {
            self.p.to_string()
        } else {
            format!("{}^{degree}", self.p)
        }
    }
}
