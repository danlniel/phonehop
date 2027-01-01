//! Who is in a conversation. Android keeps its people beside each message, and Google Messages
//! may put the name of an RCS group there in their place.

use crate::category::phone_data::messages::OWN_NUMBER;

/// Google Messages names an RCS group so, in place of the people in it. A company is
/// `…@bot.rcs.google.com`, and that is its address.
const RCS_GROUP: &str = "@rcs.google.com";

/// Whether this is an RCS group's own name, which is nobody's address.
pub(super) fn is_rcs_group(address: &str) -> bool {
    address.ends_with(RCS_GROUP)
}

/// Whether this can be somebody in a conversation: not the phone's own number, and not an RCS
/// group's name.
pub(super) fn is_person(address: &str) -> bool {
    !address.is_empty() && address != OWN_NUMBER && !is_rcs_group(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_rcs_group_is_nobody_and_a_company_is_somebody() {
        assert!(is_rcs_group("abc123@rcs.google.com"));
        for somebody in ["x@bot.rcs.google.com", "+491705551234", "ada@example.com"] {
            assert!(!is_rcs_group(somebody) && is_person(somebody), "{somebody}");
        }
        for nobody in ["abc123@rcs.google.com", OWN_NUMBER, ""] {
            assert!(!is_person(nobody), "{nobody}");
        }
    }
}
