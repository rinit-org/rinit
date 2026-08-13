use serde::{
    Deserialize,
    Serialize,
};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Virtual {
    pub name: String,
    pub providers: Vec<String>,
}
