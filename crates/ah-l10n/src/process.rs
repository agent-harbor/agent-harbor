// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`process_localizer!`](crate::process_localizer): the interface-language
//! holder a surface keeps (specs/Localization.md § TUI, § Slint launcher).
//!
//! A surface's interface language is one per process, chosen at start from
//! the `locale` key (environment `AH_LOCALE`) and the OS locale. The macro
//! expands, in the module that invokes it, to:
//!
//! - `init(configured, dir)`: resolves the process localizer once (the first
//!   call wins) and returns the providers' refusals for the caller to log;
//! - `localizer()`: the calling thread's override, else the process's
//!   (resolved from the environment if `init` was never called);
//! - `tr(&msg)`: formats a message in the current interface language;
//! - `english()`: an English localizer, for text that stays English;
//! - `with_localizer(localizer, f)`: overrides the localizer on the calling
//!   thread only while `f` runs, so parallel tests do not see each other;
//! - `for_locale(tag)`: a localizer for one locale that reads no environment.

/// Generates a surface's localizer holder over its compiled `CATALOGS`
/// (see the [module documentation](crate::process)).
#[macro_export]
macro_rules! process_localizer {
    ($catalogs:path) => {
        static __AH_L10N_PROCESS: ::std::sync::OnceLock<::std::sync::Arc<$crate::Localizer>> =
            ::std::sync::OnceLock::new();
        static __AH_L10N_ENGLISH: ::std::sync::OnceLock<$crate::Localizer> = ::std::sync::OnceLock::new();

        ::std::thread_local! {
            static __AH_L10N_OVERRIDE: ::std::cell::RefCell<::std::option::Option<::std::sync::Arc<$crate::Localizer>>> =
                const { ::std::cell::RefCell::new(::std::option::Option::None) };
        }

        fn __ah_l10n_build(
            configured: ::std::option::Option<&str>,
            dir: ::std::option::Option<::std::path::PathBuf>,
        ) -> $crate::Localizer {
            $crate::Localizer::builder(&$catalogs)
                .configured(configured)
                .env($crate::LocaleEnv::from_process())
                .files_dir(dir)
                .build()
        }

        /// Resolves the process's interface language from the `locale` and
        /// `l10n.dir` configuration values; the first call wins. Returns the
        /// providers' refusals for the caller to log.
        pub fn init(
            configured: ::std::option::Option<&str>,
            dir: ::std::option::Option<::std::path::PathBuf>,
        ) -> ::std::vec::Vec<$crate::catalog::Refusal> {
            __AH_L10N_PROCESS
                .get_or_init(|| ::std::sync::Arc::new(__ah_l10n_build(configured, dir)))
                .refusals()
                .to_vec()
        }

        /// The calling thread's localizer: its `with_localizer` override, else
        /// the process's (resolved from the environment if `init` was not called).
        pub fn localizer() -> ::std::sync::Arc<$crate::Localizer> {
            __AH_L10N_OVERRIDE.with(|current| current.borrow().clone()).unwrap_or_else(|| {
                __AH_L10N_PROCESS.get_or_init(|| ::std::sync::Arc::new(__ah_l10n_build(None, None))).clone()
            })
        }

        /// Formats a message in the current interface language.
        pub fn tr(msg: &$crate::Msg) -> ::std::string::String {
            localizer().format(msg)
        }

        /// An English localizer, for text that stays English whatever the locale.
        pub fn english() -> &'static $crate::Localizer {
            __AH_L10N_ENGLISH.get_or_init(|| $crate::Localizer::builder(&$catalogs).configured(Some("en")).build())
        }

        /// Runs `f` with `localizer` as the calling thread's localizer,
        /// restoring the previous one afterwards (also when `f` panics).
        pub fn with_localizer<R>(localizer: $crate::Localizer, f: impl FnOnce() -> R) -> R {
            struct Restore(::std::option::Option<::std::sync::Arc<$crate::Localizer>>);
            impl ::std::ops::Drop for Restore {
                fn drop(&mut self) {
                    let previous = self.0.take();
                    __AH_L10N_OVERRIDE.with(|current| *current.borrow_mut() = previous);
                }
            }
            let previous =
                __AH_L10N_OVERRIDE.with(|current| current.borrow_mut().replace(::std::sync::Arc::new(localizer)));
            let _restore = Restore(previous);
            f()
        }

        /// A localizer for `locale` over these catalogs, reading no environment.
        pub fn for_locale(locale: &str) -> $crate::Localizer {
            $crate::Localizer::builder(&$catalogs).configured(Some(locale)).build()
        }
    };
}
