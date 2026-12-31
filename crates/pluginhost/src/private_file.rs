//! Files only the current user can open, the way prestissimo saves every secret: the access list
//! names the current user, full control, and nobody else, with nothing inherited from the folder,
//! from the moment the file exists. Plugins' secrets are kept in such files, encrypted to the
//! Windows account (prestissimo-secrets, where this rule lives).

pub use prestissimo_secrets::owner_only::{create_new, is_owner_only, owner_only};
