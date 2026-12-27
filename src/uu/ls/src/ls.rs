// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

// spell-checker:ignore (ToDO) somegroup nlink tabsize dired subdired dtype colorterm stringly
// spell-checker:ignore nohash strtime clocale inode

use clap::{
    Arg, ArgAction, Command,
    builder::{NonEmptyStringValueParser, PossibleValue, ValueParser},
};
use lscolors::Colorable;
#[cfg(unix)]
use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use std::borrow::Cow;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::{
    cell::OnceCell,
    ffi::{OsStr, OsString},
    fs::{self, DirEntry, FileType, Metadata},
    io::{BufWriter, ErrorKind, Stdout, Write, stdout},
    ops::RangeInclusive,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(all(feature = "vnfs", target_os = "linux"))]
use vnfs::directory::DirEntry as VnfsDirEntry;

#[cfg(unix)]
use uucore::libc::{S_IXGRP, S_IXOTH, S_IXUSR};
use uucore::{
    display::Quotable,
    error::{UError, UResult, set_exit_code, strip_errno},
    format_usage,
    fs::FileInformation,
    os_str_as_bytes_lossy,
    parser::shortcut_value_parser::ShortcutValueParser,
    quoting_style, show, translate,
    version_cmp::version_cmp,
};

mod colors;
mod config;
mod dired;
mod display;
mod meta;

pub mod output;
pub use config::{Config, options};
pub use display::Format;
pub use output::{EntryInfo, LsOutput, StreamMode, StreamingOutput};

#[cfg(all(feature = "vnfs", target_os = "linux"))]
mod nfs;

use colors::StyleManager;
use config::options::QUOTING_STYLE;
use config::{Dereference, Files, Sort};
use dired::DiredOutput;
use display::{display_items, display_size, should_display_dir_entry, show_dir_name};
use meta::{LsDirEntry, LsFileType, LsMeta, LsReadDir};

#[derive(Debug, thiserror::Error)]
enum LsError {
    #[error("{}", translate!("ls-error-invalid-line-width", "width" => format!("'{_0}'")))]
    InvalidLineWidth(String),

    #[error("{}", translate!("ls-error-general-io", "error" => _0))]
    IOError(#[from] std::io::Error),

    #[error("{}: {}", translate!("common-write-error"), strip_errno(.0))]
    WriteError(std::io::Error),

    #[error("{}", match .1.kind() {
		ErrorKind::NotADirectory => translate!("ls-error-not-directory", "path" => .0.quote()),
        ErrorKind::NotFound => translate!("ls-error-cannot-access-no-such-file", "path" => .0.quote()),
        ErrorKind::PermissionDenied => match .1.raw_os_error().unwrap_or(1) {
            1 => translate!("ls-error-cannot-access-operation-not-permitted", "path" => .0.quote()),
            _ => if .0.is_dir() {
                translate!("ls-error-cannot-open-directory-permission-denied", "path" => .0.quote())
            } else {
                translate!("ls-error-cannot-access-permission-denied", "path" => .0.quote())
            },
        },
        _ => if 9 == .1.raw_os_error().unwrap_or(1) {
            translate!("ls-error-cannot-open-directory-bad-descriptor", "path" => .0.quote())
        } else {
            translate!("ls-error-cannot-access", "path" => .0.quote(), "error" => strip_errno(.1))
        },
    })]
    IOErrorContext(PathBuf, std::io::Error, bool),

    #[error("{}", translate!("ls-error-invalid-block-size", "size" => format!("'{_0}'")))]
    BlockSizeParseError(String),

    #[error("{}", translate!("ls-error-invalid-tab-size", "size" => .0.quote()))]
    InvalidTabSize(String),

    #[error("{}", translate!("ls-error-dired-and-zero-incompatible"))]
    DiredAndZeroAreIncompatible,

    #[error("{}", translate!("ls-error-not-listing-already-listed", "path" => .0.maybe_quote()))]
    AlreadyListedError(PathBuf),

    #[error("{}", translate!("ls-error-invalid-time-style", "style" => .0.quote()))]
    TimeStyleParseError(String),
}

impl UError for LsError {
    fn code(&self) -> i32 {
        match self {
            Self::IOError(_) | Self::IOErrorContext(_, _, false) => 1,
            _ => 2,
        }
    }
}

#[uucore::main]
pub fn uumain(args: impl uucore::Args) -> UResult<()> {
    // The arguments are kept for the caret in SIZE diagnostics, which echoes
    // the command line.
    let (matches, diag_args) = uucore::clap_localization::handle_clap_result_with_diagnostics(
        uu_app(),
        args.collect(),
        2,
    )?;

    uucore::i18n::collator::init_locale_collation();

    let config = Config::from(&matches, diag_args.as_deref())?;

    let locs = matches
        .get_many::<OsString>(options::PATHS)
        .map_or_else(|| vec![Path::new(".")], |v| v.map(Path::new).collect());

    list(locs, &config)
}

pub fn uu_app() -> Command {
    uucore::clap_localization::configure_localized_command(
        Command::new("ls")
            .version(uucore::crate_version!())
            .override_usage(format_usage(&translate!("ls-usage")))
            .about(translate!("ls-about")),
    )
    .infer_long_args(true)
    .disable_help_flag(true)
    .args_override_self(true)
    .arg(
        Arg::new(options::HELP)
            .long(options::HELP)
            .help(translate!("ls-help-print-help"))
            .action(ArgAction::Help),
    )
    // Format arguments
    .arg(
        Arg::new(options::FORMAT)
            .long(options::FORMAT)
            .help(translate!("ls-help-set-display-format"))
            .value_parser(ShortcutValueParser::new([
                "long",
                "verbose",
                "single-column",
                "columns",
                "vertical",
                "across",
                "horizontal",
                "commas",
            ]))
            .hide_possible_values(true)
            .overrides_with_all([
                options::FORMAT,
                options::format::COLUMNS,
                options::format::LONG,
                options::format::ACROSS,
                options::format::COLUMNS,
            ]),
    )
    .arg(
        Arg::new(options::format::COLUMNS)
            .short('C')
            .help(translate!("ls-help-display-files-columns"))
            .overrides_with_all([
                options::FORMAT,
                options::format::COLUMNS,
                options::format::LONG,
                options::format::ACROSS,
                options::format::COLUMNS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::LONG)
            .short('l')
            .long(options::format::LONG)
            .help(translate!("ls-help-display-detailed-info"))
            .overrides_with_all([
                options::FORMAT,
                options::format::COLUMNS,
                options::format::LONG,
                options::format::ACROSS,
                options::format::COLUMNS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::ACROSS)
            .short('x')
            .help(translate!("ls-help-list-entries-rows"))
            .overrides_with_all([
                options::FORMAT,
                options::format::COLUMNS,
                options::format::LONG,
                options::format::ACROSS,
                options::format::COLUMNS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::TAB_SIZE)
            .short('T')
            .long(options::format::TAB_SIZE)
            .env("TABSIZE")
            .value_name("COLS")
            .help(translate!("ls-help-assume-tab-stops")),
    )
    .arg(
        Arg::new(options::format::COMMAS)
            .short('m')
            .help(translate!("ls-help-list-entries-commas"))
            .overrides_with_all([
                options::FORMAT,
                options::format::COLUMNS,
                options::format::LONG,
                options::format::ACROSS,
                options::format::COLUMNS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::ZERO)
            .long(options::ZERO)
            .overrides_with(options::ZERO)
            .help(translate!("ls-help-list-entries-nul"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::DIRED)
            .long(options::DIRED)
            .short('D')
            .help(translate!("ls-help-generate-dired-output"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::HYPERLINK)
            .long(options::HYPERLINK)
            .help(translate!("ls-help-hyperlink-filenames"))
            .value_parser(ShortcutValueParser::new([
                PossibleValue::new("always").alias("yes").alias("force"),
                PossibleValue::new("auto").alias("tty").alias("if-tty"),
                PossibleValue::new("never").alias("no").alias("none"),
            ]))
            .require_equals(true)
            .num_args(0..=1)
            .default_missing_value("always")
            .default_value("never")
            .value_name("WHEN"),
    )
    // The next four arguments do not override with the other format
    // options, see the comment in Config::from for the reason.
    // Ideally, they would use Arg::override_with, with their own name
    // but that doesn't seem to work in all cases. Example:
    // ls -1g1
    // even though `ls -11` and `ls -1 -g -1` work.
    .arg(
        Arg::new(options::format::ONE_LINE)
            .short('1')
            .help(translate!("ls-help-list-one-file-per-line"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::LONG_NO_GROUP)
            .short('o')
            .help(translate!("ls-help-long-format-no-group"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::LONG_NO_OWNER)
            .short('g')
            .help(translate!("ls-help-long-no-owner"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::format::LONG_NUMERIC_UID_GID)
            .short('n')
            .long(options::format::LONG_NUMERIC_UID_GID)
            .help(translate!("ls-help-long-numeric-uid-gid"))
            .action(ArgAction::SetTrue),
    )
    // Quoting style
    .arg(
        quoting_style::parser::clap_quoting_argument().overrides_with_all([
            QUOTING_STYLE,
            options::quoting::LITERAL,
            options::quoting::ESCAPE,
            options::quoting::C,
        ]),
    )
    .arg(
        Arg::new(options::quoting::LITERAL)
            .short('N')
            .long(options::quoting::LITERAL)
            .alias("l")
            .help(translate!("ls-help-literal-quoting-style"))
            .overrides_with_all([
                QUOTING_STYLE,
                options::quoting::LITERAL,
                options::quoting::ESCAPE,
                options::quoting::C,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::quoting::ESCAPE)
            .short('b')
            .long(options::quoting::ESCAPE)
            .help(translate!("ls-help-escape-quoting-style"))
            .overrides_with_all([
                QUOTING_STYLE,
                options::quoting::LITERAL,
                options::quoting::ESCAPE,
                options::quoting::C,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::quoting::C)
            .short('Q')
            .long(options::quoting::C)
            .help(translate!("ls-help-c-quoting-style"))
            .overrides_with_all([
                QUOTING_STYLE,
                options::quoting::LITERAL,
                options::quoting::ESCAPE,
                options::quoting::C,
            ])
            .action(ArgAction::SetTrue),
    )
    // Control characters
    .arg(
        Arg::new(options::HIDE_CONTROL_CHARS)
            .short('q')
            .long(options::HIDE_CONTROL_CHARS)
            .help(translate!("ls-help-replace-control-chars"))
            .overrides_with_all([options::HIDE_CONTROL_CHARS, options::SHOW_CONTROL_CHARS])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::SHOW_CONTROL_CHARS)
            .long(options::SHOW_CONTROL_CHARS)
            .help(translate!("ls-help-show-control-chars"))
            .overrides_with_all([options::HIDE_CONTROL_CHARS, options::SHOW_CONTROL_CHARS])
            .action(ArgAction::SetTrue),
    )
    // Time arguments
    .arg(
        Arg::new(options::TIME)
            .long(options::TIME)
            .help(translate!("ls-help-time-type"))
            .value_name("type")
            .value_parser(ShortcutValueParser::new([
                PossibleValue::new("atime").alias("access").alias("use"),
                PossibleValue::new("ctime").alias("status"),
                PossibleValue::new("mtime").alias("modification"),
                PossibleValue::new("birth").alias("creation"),
            ]))
            .hide_possible_values(true)
            .overrides_with_all([options::TIME, options::time::ACCESS, options::time::CHANGE]),
    )
    .arg(
        Arg::new(options::time::CHANGE)
            .short('c')
            .help(translate!("ls-help-time-change"))
            .overrides_with_all([options::TIME, options::time::ACCESS, options::time::CHANGE])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::time::ACCESS)
            .short('u')
            .help(translate!("ls-help-time-access"))
            .overrides_with_all([options::TIME, options::time::ACCESS, options::time::CHANGE])
            .action(ArgAction::SetTrue),
    )
    // Hide and ignore
    .arg(
        Arg::new(options::HIDE)
            .long(options::HIDE)
            .action(ArgAction::Append)
            .value_name("PATTERN")
            .help(translate!("ls-help-hide-pattern")),
    )
    .arg(
        Arg::new(options::IGNORE)
            .short('I')
            .long(options::IGNORE)
            .action(ArgAction::Append)
            .value_name("PATTERN")
            .help(translate!("ls-help-ignore-pattern")),
    )
    .arg(
        Arg::new(options::IGNORE_BACKUPS)
            .short('B')
            .long(options::IGNORE_BACKUPS)
            .help(translate!("ls-help-ignore-backups"))
            .action(ArgAction::SetTrue),
    )
    // Sort arguments
    .arg(
        Arg::new(options::SORT)
            .long(options::SORT)
            .help(translate!("ls-help-sort-by-field"))
            .value_name("field")
            .value_parser(ShortcutValueParser::new([
                "name",
                "none",
                "time",
                "size",
                "version",
                "extension",
                "width",
            ]))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ]),
    )
    .arg(
        Arg::new(options::sort::SIZE)
            .short('S')
            .help(translate!("ls-help-sort-by-size"))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::sort::TIME)
            .short('t')
            .help(translate!("ls-help-sort-by-time"))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::sort::VERSION)
            .short('v')
            .help(translate!("ls-help-sort-by-version"))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::sort::EXTENSION)
            .short('X')
            .help(translate!("ls-help-sort-by-extension"))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::sort::NONE)
            .short('U')
            .help(translate!("ls-help-sort-none"))
            .overrides_with_all([
                options::SORT,
                options::sort::SIZE,
                options::sort::TIME,
                options::sort::NONE,
                options::sort::VERSION,
                options::sort::EXTENSION,
            ])
            .action(ArgAction::SetTrue),
    )
    // Dereferencing
    .arg(
        Arg::new(options::dereference::ALL)
            .short('L')
            .long(options::dereference::ALL)
            .help(translate!("ls-help-dereference-all"))
            .overrides_with_all([
                options::dereference::ALL,
                options::dereference::DIR_ARGS,
                options::dereference::ARGS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::dereference::DIR_ARGS)
            .long(options::dereference::DIR_ARGS)
            .help(translate!("ls-help-dereference-dir-args"))
            .overrides_with_all([
                options::dereference::ALL,
                options::dereference::DIR_ARGS,
                options::dereference::ARGS,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::dereference::ARGS)
            .short('H')
            .long(options::dereference::ARGS)
            .help(translate!("ls-help-dereference-args"))
            .overrides_with_all([
                options::dereference::ALL,
                options::dereference::DIR_ARGS,
                options::dereference::ARGS,
            ])
            .action(ArgAction::SetTrue),
    )
    // Long format options
    .arg(
        Arg::new(options::NO_GROUP)
            .long(options::NO_GROUP)
            .short('G')
            .help(translate!("ls-help-no-group"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::AUTHOR)
            .long(options::AUTHOR)
            .help(translate!("ls-help-author"))
            .action(ArgAction::SetTrue),
    )
    // Other Flags
    .arg(
        Arg::new(options::files::ALL)
            .short('a')
            .long(options::files::ALL)
            // Overrides -A (as the order matters)
            .overrides_with_all([options::files::ALL, options::files::ALMOST_ALL])
            .help(translate!("ls-help-all-files"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::files::ALMOST_ALL)
            .short('A')
            .long(options::files::ALMOST_ALL)
            // Overrides -a (as the order matters)
            .overrides_with_all([options::files::ALL, options::files::ALMOST_ALL])
            .help(translate!("ls-help-almost-all"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::files::UNSORTED_ALL)
            .short('f')
            .help(translate!("ls-help-unsorted-all"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::DIRECTORY)
            .short('d')
            .long(options::DIRECTORY)
            .help(translate!("ls-help-directory"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::size::HUMAN_READABLE)
            .short('h')
            .long(options::size::HUMAN_READABLE)
            .help(translate!("ls-help-human-readable"))
            .overrides_with_all([options::size::BLOCK_SIZE, options::size::SI])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::size::KIBIBYTES)
            .short('k')
            .long(options::size::KIBIBYTES)
            .help(translate!("ls-help-kibibytes"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::size::SI)
            .long(options::size::SI)
            .help(translate!("ls-help-si"))
            .overrides_with_all([options::size::BLOCK_SIZE, options::size::HUMAN_READABLE])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::size::BLOCK_SIZE)
            .long(options::size::BLOCK_SIZE)
            .value_name("BLOCK_SIZE")
            .help(translate!("ls-help-block-size"))
            .overrides_with_all([options::size::SI, options::size::HUMAN_READABLE]),
    )
    .arg(
        Arg::new(options::INODE)
            .short('i')
            .long(options::INODE)
            .help(translate!("ls-help-print-inode"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::REVERSE)
            .short('r')
            .long(options::REVERSE)
            .help(translate!("ls-help-reverse-sort"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::RECURSIVE)
            .short('R')
            .long(options::RECURSIVE)
            .help(translate!("ls-help-recursive"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::WIDTH)
            .long(options::WIDTH)
            .short('w')
            .help(translate!("ls-help-terminal-width"))
            .value_name("COLS"),
    )
    .arg(
        Arg::new(options::size::ALLOCATION_SIZE)
            .short('s')
            .long(options::size::ALLOCATION_SIZE)
            .help(translate!("ls-help-allocation-size"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::COLOR)
            .long(options::COLOR)
            .help(translate!("ls-help-color-output"))
            .value_parser(ShortcutValueParser::new([
                PossibleValue::new("always").alias("yes").alias("force"),
                PossibleValue::new("auto").alias("tty").alias("if-tty"),
                PossibleValue::new("never").alias("no").alias("none"),
            ]))
            .require_equals(true)
            .num_args(0..=1),
    )
    .arg(
        Arg::new(options::INDICATOR_STYLE)
            .long(options::INDICATOR_STYLE)
            .help(translate!("ls-help-indicator-style"))
            .value_parser(ShortcutValueParser::new([
                "none",
                "slash",
                "file-type",
                "classify",
            ]))
            .overrides_with_all([
                options::indicator_style::FILE_TYPE,
                options::indicator_style::SLASH,
                options::indicator_style::CLASSIFY,
                options::INDICATOR_STYLE,
            ]),
    )
    .arg(
        // The --classify flag can take an optional when argument to
        // control its behavior from version 9 of GNU coreutils.
        // There is currently an inconsistency where GNU coreutils allows only
        // the long form of the flag to take the argument while we allow it
        // for both the long and short form of the flag.
        Arg::new(options::indicator_style::CLASSIFY)
            .short('F')
            .long(options::indicator_style::CLASSIFY)
            .help(translate!("ls-help-classify"))
            .value_name("when")
            .value_parser(ShortcutValueParser::new([
                PossibleValue::new("always").alias("yes").alias("force"),
                PossibleValue::new("auto").alias("tty").alias("if-tty"),
                PossibleValue::new("never").alias("no").alias("none"),
            ]))
            .default_missing_value("always")
            .require_equals(true)
            .num_args(0..=1)
            .overrides_with_all([
                options::indicator_style::FILE_TYPE,
                options::indicator_style::SLASH,
                options::indicator_style::CLASSIFY,
                options::INDICATOR_STYLE,
            ]),
    )
    .arg(
        Arg::new(options::indicator_style::FILE_TYPE)
            .long(options::indicator_style::FILE_TYPE)
            .help(translate!("ls-help-file-type"))
            .overrides_with_all([
                options::indicator_style::FILE_TYPE,
                options::indicator_style::SLASH,
                options::indicator_style::CLASSIFY,
                options::INDICATOR_STYLE,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::indicator_style::SLASH)
            .short('p')
            .help(translate!("ls-help-slash-directories"))
            .overrides_with_all([
                options::indicator_style::FILE_TYPE,
                options::indicator_style::SLASH,
                options::indicator_style::CLASSIFY,
                options::INDICATOR_STYLE,
            ])
            .action(ArgAction::SetTrue),
    )
    .arg(
        //This still needs support for posix-*
        Arg::new(options::TIME_STYLE)
            .long(options::TIME_STYLE)
            .help(translate!("ls-help-time-style"))
            .value_name("TIME_STYLE")
            .env("TIME_STYLE")
            .value_parser(NonEmptyStringValueParser::new())
            .overrides_with_all([options::TIME_STYLE]),
    )
    .arg(
        Arg::new(options::FULL_TIME)
            .long(options::FULL_TIME)
            .overrides_with(options::FULL_TIME)
            .help(translate!("ls-help-full-time"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::CONTEXT)
            .short('Z')
            .long(options::CONTEXT)
            .help(translate!("ls-help-context"))
            .action(ArgAction::SetTrue),
    )
    .arg(
        Arg::new(options::GROUP_DIRECTORIES_FIRST)
            .long(options::GROUP_DIRECTORIES_FIRST)
            .help(translate!("ls-help-group-directories-first"))
            .action(ArgAction::SetTrue),
    )
    // Positional arguments
    .arg(
        Arg::new(options::PATHS)
            .hide(true)
            .action(ArgAction::Append)
            .value_hint(clap::ValueHint::AnyPath)
            .value_parser(ValueParser::os_string()),
    )
    .after_help(translate!("ls-after-help"))
}

/// Represents the possible values of [`PathData::display_name`]. The reason this is a
/// separate enum is to avoid a self-referential struct, as it is moved in hot loops.
#[derive(Debug, Clone)]
enum PathDataDisplayName<'a> {
    SelfReferential,
    Custom(Cow<'a, OsStr>),
}

#[derive(Debug)]
struct CachedFileType {
    display: LsFileType,
    native: Option<FileType>,
}

impl CachedFileType {
    fn from_std(file_type: FileType) -> Self {
        Self {
            display: LsFileType::from_std(file_type),
            native: Some(file_type),
        }
    }
}

/// Represents a Path along with it's associated data.
/// Any data that will be reused several times makes sense to be added to this structure.
/// Caching data here helps eliminate redundant syscalls to fetch same information.
/// Internal representation of file/directory entry data.
///
/// This struct is used internally for file enumeration. It can be converted
/// to [`EntryInfo`] for programmatic access via the [`LsOutput`] trait.
#[derive(Debug)]
pub struct PathData<'a> {
    // Result<MetaData> got from symlink_metadata() or metadata() based on config
    md: OnceCell<Option<LsMeta>>,
    ft: OnceCell<Option<CachedFileType>>,
    // can be used to avoid reading the filetype. Can be also called d_type:
    // https://www.gnu.org/software/libc/manual/html_node/Directory-Entries.html
    de: RefCell<Option<DirEntry>>,
    security_context: OnceCell<Box<str>>,
    // Name of the file - will be empty for . or ..
    display_name: PathDataDisplayName<'a>,
    // PathBuf that all above data corresponds to
    p_buf: Cow<'a, Path>,
    must_dereference: bool,
    command_line: bool,
    is_dot_dir: bool,
}

impl<'a> PathData<'a> {
    /// Convert this [`PathData`] to an [`EntryInfo`] for programmatic access
    pub fn to_entry_info(&self, config: &Config) -> EntryInfo {
        let native_file_type = self.cached_file_type().and_then(|kind| kind.native);
        // Programmatic callers need complete native metadata.
        let metadata = self.metadata().and_then(|m| {
            m.as_std_metadata()
                .cloned()
                .or_else(|| self.read_native_metadata())
        });
        EntryInfo {
            path: self.p_buf.clone().into_owned(),
            display_name: self.display_name().to_os_string(),
            file_type: native_file_type.or_else(|| metadata.as_ref().map(Metadata::file_type)),
            metadata,
            security_context: self.security_context(config).to_string(),
            command_line: self.command_line,
            must_dereference: self.must_dereference,
        }
    }

    fn new(
        p_buf: Cow<'a, Path>,
        dir_entry: Option<DirEntry>,
        file_name: Option<Cow<'a, OsStr>>,
        config: &Config,
        command_line: bool,
        is_dot_dir: bool,
    ) -> Self {
        // We cannot use `Path::ends_with` or `Path::Components`, because they remove occurrences of '.'
        // For '..', the filename is None
        let display_name = if let Some(name) = file_name {
            PathDataDisplayName::Custom(name)
        } else if command_line {
            PathDataDisplayName::SelfReferential
        } else {
            PathDataDisplayName::Custom(
                dir_entry
                    .as_ref()
                    .map(DirEntry::file_name)
                    .unwrap_or_default()
                    .into(),
            )
        };

        let md: OnceCell<Option<LsMeta>> = OnceCell::new();
        let must_dereference = match &config.dereference {
            Dereference::All => true,
            Dereference::Args => command_line,
            Dereference::DirArgs => {
                if command_line
                    && let Ok(metadata) = p_buf.metadata()
                    && metadata.is_dir()
                {
                    md.get_or_init(|| Some(LsMeta::from(metadata)));
                    true
                } else {
                    false
                }
            }
            Dereference::None => false,
        };

        // `.`, `..`, `/` and trailing `..` denote the directory itself, not a symlink: on
        // Windows/Redox `ls -l` in a symlinked dir would otherwise print `. -> target` (#6467, #7873).
        let must_dereference = must_dereference || (command_line && p_buf.file_name().is_none());

        // Why prefer to check the DirEntry file_type()?  B/c the call is
        // nearly free compared to a metadata() call on a Path
        let ft: OnceCell<Option<CachedFileType>> = OnceCell::new();
        let security_context: OnceCell<Box<str>> = OnceCell::new();

        let de: RefCell<Option<DirEntry>> = if let Some(de) = dir_entry {
            if must_dereference && let Ok(md_pb) = p_buf.metadata() {
                ft.get_or_init(|| Some(CachedFileType::from_std(md_pb.file_type())));
                md.get_or_init(|| Some(LsMeta::from(md_pb)));
            }

            if let Ok(ft_de) = de.file_type() {
                ft.get_or_init(|| Some(CachedFileType::from_std(ft_de)));
            }

            RefCell::new(Some(de))
        } else {
            RefCell::new(None)
        };

        Self {
            md,
            ft,
            de,
            security_context,
            display_name,
            p_buf,
            must_dereference,
            command_line,
            is_dot_dir,
        }
    }

    /// Construct a `PathData` for a directory entry sourced from the
    /// vectorized backend. When dereferencing is requested the metadata is
    /// left to be resolved from the local filesystem instead.
    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    fn from_vf(path: PathBuf, name: OsString, entry: VnfsDirEntry, config: &Config) -> Self {
        let ftype = entry.file_type();
        let must_dereference = matches!(&config.dereference, Dereference::All);
        let md = OnceCell::new();
        let ft = OnceCell::new();
        let security_context = OnceCell::new();
        if !must_dereference {
            let (_, attrs) = entry.into_parts();
            let _ = md.set(Some(LsMeta::from(attrs)));
            let _ = ft.set(Some(CachedFileType {
                display: LsFileType::from_vf_type(ftype),
                native: None,
            }));
        }
        Self {
            md,
            ft,
            de: RefCell::new(None),
            security_context,
            display_name: PathDataDisplayName::Custom(Cow::Owned(name)),
            p_buf: Cow::Owned(path),
            must_dereference,
            command_line: false,
            is_dot_dir: false,
        }
    }

    fn read_native_metadata(&self) -> Option<Metadata> {
        // DirEntry's cached path metadata avoids a new lookup when possible.
        let metadata = if self.must_dereference {
            self.path().metadata()
        } else if let Some(dir_entry) = RefCell::take(&self.de) {
            dir_entry.metadata()
        } else {
            self.path().symlink_metadata()
        };

        match metadata {
            Ok(metadata) => Some(metadata),
            Err(err) => {
                let _ = stdout().lock().flush();
                // Match GNU's handling of dangling file descriptors.
                if self.must_dereference
                    && err.raw_os_error() == Some(9)
                    && let Ok(file) = self.path().read_link()
                {
                    return file.symlink_metadata().ok();
                }
                show!(LsError::IOErrorContext(
                    self.path().to_path_buf(),
                    err,
                    self.command_line
                ));
                None
            }
        }
    }

    fn metadata(&self) -> Option<&LsMeta> {
        self.md
            .get_or_init(|| self.read_native_metadata().map(LsMeta::from))
            .as_ref()
    }

    fn cached_file_type(&self) -> Option<&CachedFileType> {
        if self.must_dereference {
            self.metadata();
        }
        self.ft
            .get_or_init(|| {
                self.metadata().map(|metadata| CachedFileType {
                    display: metadata.file_type(),
                    native: metadata.as_std_metadata().map(Metadata::file_type),
                })
            })
            .as_ref()
    }

    fn file_type(&self) -> Option<&LsFileType> {
        self.cached_file_type().map(|kind| &kind.display)
    }

    fn is_dangling_link(&self) -> bool {
        // deref enabled, self is real dir entry, self has metadata associated with link, but not with target
        self.must_dereference && self.file_type().is_none() && self.metadata().is_none()
    }

    #[cfg(unix)]
    fn is_executable_file(&self) -> bool {
        self.file_type()
            .is_some_and(|file_type| file_type.is_file())
            && self.metadata().is_some_and(file_is_executable)
    }

    fn security_context(&self, config: &Config) -> &str {
        self.security_context.get_or_init(|| {
            // metadata() reports lookup errors once and retains the result for all columns.
            if self.must_dereference && self.metadata().is_none() {
                return "?".into();
            }
            get_security_context(&self.p_buf, self.must_dereference, config).into()
        })
    }

    fn path(&self) -> &Path {
        &self.p_buf
    }

    fn display_name(&self) -> &OsStr {
        match self.display_name {
            PathDataDisplayName::SelfReferential => self.p_buf.as_os_str(),
            PathDataDisplayName::Custom(ref cow) => cow,
        }
    }

    fn file_name(&self) -> &OsStr {
        match self.display_name {
            PathDataDisplayName::SelfReferential => {
                self.p_buf.file_name().unwrap_or(self.p_buf.as_os_str())
            }
            PathDataDisplayName::Custom(ref cow) => cow,
        }
    }
}

impl Colorable for PathData<'_> {
    fn file_name(&self) -> OsString {
        self.display_name().to_os_string()
    }
    fn file_type(&self) -> Option<FileType> {
        // The vectorized backend cannot reconstruct a `std::fs::FileType`;
        // coloring is only available for locally-statted entries.
        self.metadata()
            .and_then(|m| m.as_std_metadata().map(Metadata::file_type))
    }
    fn metadata(&self) -> Option<Metadata> {
        self.metadata().and_then(|m| m.as_std_metadata().cloned())
    }
    fn path(&self) -> PathBuf {
        self.path().to_path_buf()
    }
}

// A struct to encapsulate state that is passed around from `list` functions.
#[cfg_attr(not(unix), allow(dead_code))]
struct ListState<'a> {
    out: BufWriter<Stdout>,
    style_manager: Option<StyleManager<'a>>,
    // TODO: More benchmarking with different use cases is required here.
    // From experiments, BTreeMap may be faster than HashMap, especially as the
    // number of users/groups is very limited. It seems like nohash::IntMap
    // performance was equivalent to BTreeMap.
    // It's possible a simple vector linear(binary?) search implementation would be even faster.
    #[cfg(unix)]
    uid_cache: FxHashMap<u32, String>,
    #[cfg(unix)]
    gid_cache: FxHashMap<u32, String>,
    #[cfg(not(unix))]
    uid_cache: (),
    #[cfg(not(unix))]
    gid_cache: (),
    recent_time_range: RangeInclusive<SystemTime>,
    display_buf: Vec<u8>,
}

/// Text output implementation that formats entries for terminal display.
///
/// This is the default output sink used by [`list`] for standard ls behavior.
/// It handles all text formatting including colors, columns, long format, etc.
pub struct TextOutput<'a> {
    state: ListState<'a>,
    dired: DiredOutput,
}

impl<'a> TextOutput<'a> {
    pub fn new(config: &'a Config) -> Self {
        Self {
            state: ListState {
                out: BufWriter::new(stdout()),
                style_manager: config.color.as_ref().map(StyleManager::new),
                #[cfg(unix)]
                uid_cache: FxHashMap::default(),
                #[cfg(unix)]
                gid_cache: FxHashMap::default(),
                #[cfg(not(unix))]
                uid_cache: (),
                #[cfg(not(unix))]
                gid_cache: (),
                // Use "recent" format for files modified within the last ~0.5 years (31556952s).
                // According to GNU a Gregorian year has 365.2425 * 24 * 60 * 60 == 31556952 seconds on the average.
                recent_time_range: (SystemTime::now() - Duration::new(31_556_952 / 2, 0))
                    ..=SystemTime::now(),
                display_buf: Vec::with_capacity(if config.format == Format::Long {
                    128
                } else {
                    0
                }),
            },
            dired: DiredOutput::default(),
        }
    }
}

impl LsOutput for TextOutput<'_> {
    fn write_entries(&mut self, entries: &[PathData], config: &Config) -> UResult<()> {
        display_items(entries, config, &mut self.state, &mut self.dired)
    }

    fn write_dir_header(
        &mut self,
        path_data: &PathData,
        config: &Config,
        is_first: bool,
    ) -> UResult<()> {
        if !is_first {
            writeln!(self.state.out)?;
            if config.dired {
                self.dired.line_offset += 1; // account for the blank line before recursive directory headings
                self.dired.padding = 0;
            }
        }
        if config.dired {
            dired::indent(&mut self.state.out)?;
        }
        let name_len = show_dir_name(path_data, &mut self.state.out, config)?;
        writeln!(self.state.out)?;
        if config.dired {
            // The header is rendered with the quoting style in force, so the
            // offsets must follow the rendered name, not the raw path.
            dired::calculate_subdired(&mut self.dired, name_len);
            dired::add_dir_name(&mut self.dired, name_len);
        }
        Ok(())
    }

    fn write_total(&mut self, total_size: u64, config: &Config) -> UResult<()> {
        if config.dired {
            dired::indent(&mut self.state.out)?;
        }
        let total = translate!("ls-total", "size" => display_size(total_size, config));
        let total_len = total.len() + 1;
        self.state.out.write_all(total.as_bytes())?;
        self.state.out.write_all(&[config.line_ending as u8])?;
        if config.dired {
            dired::add_total(&mut self.dired, total_len);
        }
        Ok(())
    }

    fn flush(&mut self) -> UResult<()> {
        self.state.out.flush().map_err(LsError::WriteError)?;
        Ok(())
    }

    fn finalize(&mut self, config: &Config) -> UResult<()> {
        if config.dired && !config.hyperlink {
            dired::print_dired_output(config, &self.dired, &mut self.state.out)?;
        }
        Ok(())
    }

    fn initialize(&mut self, config: &Config) -> UResult<()> {
        if let Some(style_manager) = self
            .state
            .style_manager
            .as_mut()
            .filter(|s| s.get_normal_style().is_some())
        {
            let to_write = style_manager.reset(true);
            write!(self.state.out, "{to_write}")?;
            if config.dired {
                // This reset is written before any listing, so the --dired
                // offsets have to start after it.
                self.dired.line_offset += to_write.len();
            }
        }
        Ok(())
    }
}

/// Lists files and directories, sending structured output to a custom sink.
///
/// This function provides programmatic access to ls functionality without
/// requiring text parsing. It enumerates files and directories according
/// to the provided configuration and sends each entry to the output sink.
///
/// # Arguments
///
/// * `locs` - Paths to list
/// * `config` - Configuration controlling listing behavior
/// * `output` - A sink implementing [`LsOutput`] to receive entries
///
/// # Example
///
/// ```ignore
/// use uu_ls::{Config, list_with_output, StreamingOutput};
/// use std::path::Path;
///
/// let config = Config::from(&matches, None)?;
/// let mut output = StreamingOutput::new();
/// list_with_output(vec![Path::new(".")], &config, &mut output)?;
///
/// for entry in output.entries() {
///     println!("{}: {:?}", entry.display_name.to_string_lossy(), entry.file_type);
/// }
/// ```
pub fn list_with_output<O: LsOutput>(
    locs: Vec<&Path>,
    config: &Config,
    output: &mut O,
) -> UResult<()> {
    let mut files = Vec::with_capacity(locs.len());
    let mut dirs = Vec::with_capacity(locs.len());
    let initial_locs_len = locs.len();

    for loc in locs {
        let path_data = PathData::new(loc.into(), None, None, config, true, false);

        // Getting metadata here is no big deal as it's just the CWD
        // and we really just want to know if the strings exist as files/dirs
        //
        // Proper GNU handling is don't show if dereferenced symlink DNE
        // but only for the base dir, for a child dir show, and print ?s
        // in long format
        if path_data.metadata().is_none() {
            continue;
        }

        let show_dir_contents = if let Some(ft) = path_data.file_type() {
            !config.directory && ft.is_dir()
        } else {
            set_exit_code(1);
            false
        };

        if show_dir_contents {
            dirs.push(path_data);
        } else {
            files.push(path_data);
        }
    }

    sort_entries(&mut files, config);
    sort_entries(&mut dirs, config);

    output.initialize(config)?;

    // Write file entries.
    if matches!(output.stream_mode(), StreamMode::Streaming) {
        for file_entry in &files {
            output.write_entry(&file_entry.to_entry_info(config))?;
        }
    } else {
        output.write_entries(&files, config)?;
    }

    let mut entries = Vec::<PathData>::with_capacity(2);

    // Batch-open multiple directory operands on NFS in one vectorized call
    // (the vnfs backend lists many directories in a few compounds).
    let mut batched_many: Option<Vec<Option<LsReadDir>>> = {
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        {
            if !config.recursive && dirs.len() >= 2 {
                let paths: Vec<&Path> = dirs.iter().map(PathData::path).collect();
                nfs::try_open_many_vf(&paths, config).unwrap_or(None)
            } else {
                None
            }
        }
        #[cfg(not(all(feature = "vnfs", target_os = "linux")))]
        {
            None
        }
    };

    for (pos, path_data) in dirs.iter().enumerate() {
        // Vectorized recursive fast path: walk the whole subtree in few large
        // compounds and render it in ls -R order.
        #[cfg(all(feature = "vnfs", target_os = "linux"))]
        if config.recursive && list_recursive_vf(path_data, config, output, pos, files.is_empty())?
        {
            continue;
        }
        // Do read_dir call here to match GNU semantics by printing
        // read_dir errors before directory headings, names and totals
        let read_dir = if let Some(b) = batched_many.as_mut() {
            match b.get_mut(pos).and_then(Option::take) {
                Some(rd) => Ok(rd),
                None => open_dir(path_data.path(), config),
            }
        } else {
            open_dir(path_data.path(), config)
        };
        let read_dir = match read_dir {
            Err(err) => {
                // flush stdout buffer before the error to preserve formatting and order
                output.flush()?;
                show!(LsError::IOErrorContext(
                    path_data.path().to_path_buf(),
                    err,
                    path_data.command_line
                ));
                continue;
            }
            Ok(rd) => rd,
        };

        // Write dir heading for multiple arguments or recursive mode
        if initial_locs_len > 1 || config.recursive {
            let is_first = pos == 0 && files.is_empty();
            output.write_dir_header(path_data, config, is_first)?;
        }

        // Only recursion can revisit a directory, so only then is it worth a
        // stat to remember this one; without -R the set is never consulted.
        let mut listed_ancestors = FxHashSet::default();
        let id = if config.recursive {
            let info = FileInformation::from_path(path_data.path(), path_data.must_dereference)?;
            let id = DirId::new(&info);
            listed_ancestors.insert(id);
            Some(id)
        } else {
            None
        };

        enter_directory(
            path_data,
            read_dir,
            config,
            id,
            &mut listed_ancestors,
            output,
            &mut entries,
        )?;

        debug_assert!(listed_ancestors.is_empty());
    }

    output.finalize(config)?;
    output.flush()?;
    Ok(())
}

/// Build the path for the ".." entry of `parent`.
///
/// On WASI the sandbox may block access to ".." at the preopened root,
/// so fall back to the parent path itself when its metadata can't be
/// read. On other targets this is just `parent/..`.
fn dotdot_path(parent: &Path) -> PathBuf {
    let dotdot = parent.join("..");
    #[cfg(target_os = "wasi")]
    if dotdot.metadata().is_err() {
        return parent.to_path_buf();
    }
    dotdot
}

// Entries of "." get bare names, even when read through a mounted client.
fn directory_entry_path(dir: &Path, name: &OsStr) -> PathBuf {
    if dir.as_os_str() == "." {
        PathBuf::from(name)
    } else {
        dir.join(name)
    }
}

fn collect_directory_entries<O: LsOutput>(
    entries: &mut Vec<PathData>,
    path_data: &PathData,
    config: &Config,
    output: &mut O,
    read_dir: &mut LsReadDir,
) -> UResult<()> {
    entries.clear();

    if config.files == Files::All {
        entries.push(PathData::new(
            path_data.path().to_path_buf().into(),
            None,
            Some(OsStr::new(".").into()),
            config,
            false,
            true,
        ));
        entries.push(PathData::new(
            dotdot_path(path_data.path()).into(),
            None,
            Some(OsStr::new("..").into()),
            config,
            false,
            true,
        ));
    }

    let dir = path_data.path();
    for raw_entry in read_dir.by_ref() {
        match raw_entry {
            Err(err) => {
                output.flush()?;
                show!(LsError::IOError(err));
            }
            Ok(LsDirEntry::Std(dir_entry)) => {
                let file_name = dir_entry.file_name();
                if should_display_dir_entry(&dir_entry, &file_name, config) {
                    let path = directory_entry_path(dir, &file_name);
                    entries.push(PathData::new(
                        path.into(),
                        Some(dir_entry),
                        Some(file_name.into()),
                        config,
                        false,
                        false,
                    ));
                }
            }
            #[cfg(all(feature = "vnfs", target_os = "linux"))]
            Ok(LsDirEntry::Vf(entry)) => {
                let name = entry.file_name().expect("validated directory entry");
                if display::should_display(name, config) {
                    let path = directory_entry_path(dir, name);
                    let name = name.to_owned();
                    entries.push(PathData::from_vf(path, name, entry, config));
                }
            }
        }
    }

    sort_entries(entries, config);
    // Recursive scans reuse this buffer for directories of varying sizes.
    if !config.recursive && !entries.is_empty() {
        entries.shrink_to_fit();
    }

    Ok(())
}

fn write_directory_entries<O: LsOutput>(
    entries: &[PathData],
    config: &Config,
    output: &mut O,
) -> UResult<()> {
    if config.format == Format::Long || config.alloc_size {
        // GNU adds up the allocated bytes and scales the sum once, so a
        // partly used block is rounded up for the total, not once per file.
        let total_bytes: u64 = entries
            .iter()
            .map(|item| item.metadata().as_ref().map_or(0, |md| get_block_bytes(md)))
            .sum();
        output.write_total(scale_block_bytes(total_bytes, config), config)?;
    }

    if matches!(output.stream_mode(), StreamMode::Streaming) {
        for entry in entries {
            output.write_entry(&entry.to_entry_info(config))?;
        }
        Ok(())
    } else {
        output.write_entries(entries, config)
    }
}

/// Wrapper for `(dev, inode)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
struct DirId(u64, u64);

impl DirId {
    fn new(info: &FileInformation) -> Self {
        #[cfg(not(windows))]
        return Self(info.dev(), info.inode());
        #[cfg(windows)]
        return Self(info.dev(), info.file_index());
    }
}

/// Walk the subtree through VFSI and render each directory in ls -R order.
/// A failed walk can fall back to the normal path before it emits output.
#[cfg(all(feature = "vnfs", target_os = "linux"))]
fn list_recursive_vf<O: LsOutput>(
    root: &PathData,
    config: &Config,
    output: &mut O,
    pos: usize,
    files_is_empty: bool,
) -> UResult<bool> {
    let t0 = std::time::Instant::now();
    let mut entries = Vec::new();
    let mut i = 0usize;
    let outcome = nfs::try_visit_walk_vf(root.path(), config, |w| {
        let path = w.path;
        let child;
        let directory = if i == 0 {
            root
        } else {
            child = PathData::new(path.as_path().into(), None, None, config, false, false);
            &child
        };
        output.write_dir_header(directory, config, i == 0 && pos == 0 && files_is_empty)?;
        let entry_count = w.entries.len();
        collect_directory_entries(
            &mut entries,
            directory,
            config,
            output,
            &mut LsReadDir::from_vf(w.entries),
        )?;
        write_directory_entries(&entries, config, output)?;
        if std::env::var("VNFS_PROFILE").as_deref() == Ok("1") && i < 3 {
            eprintln!(
                "[profile]   dir{i} {} entries={entry_count} sofar_ms={:.1}",
                path.display(),
                t0.elapsed().as_secs_f64() * 1000.0
            );
        }
        i += 1;
        Ok(())
    })?;
    if std::env::var("VNFS_PROFILE").as_deref() == Ok("1") {
        eprintln!(
            "[profile] render_ms={:.1}",
            t0.elapsed().as_secs_f64() * 1000.0
        );
    }
    match outcome {
        nfs::WalkOutcome::Fallback => Ok(false),
        nfs::WalkOutcome::Complete => Ok(true),
        nfs::WalkOutcome::Resume(pending) => {
            for path in pending {
                let directory =
                    PathData::new(path.clone().into(), None, None, config, false, false);
                let (read_dir, id) = match open_pending_recursive_dir(&path) {
                    Ok(opened) => opened,
                    Err(error) => {
                        output.flush()?;
                        show!(LsError::IOErrorContext(path, error, false));
                        continue;
                    }
                };
                output.write_dir_header(&directory, config, false)?;
                let mut ancestors = FxHashSet::default();
                ancestors.insert(id);
                enter_directory(
                    &directory,
                    read_dir,
                    config,
                    Some(id),
                    &mut ancestors,
                    output,
                    &mut entries,
                )?;
            }
            Ok(true)
        }
    }
}

#[cfg(all(feature = "vnfs", target_os = "linux"))]
fn open_pending_recursive_dir(path: &Path) -> std::io::Result<(LsReadDir, DirId)> {
    use std::io::{Error, ErrorKind};
    use std::os::unix::fs::MetadataExt;

    let observed = fs::symlink_metadata(path)?;
    if !observed.is_dir() {
        return Err(Error::from(ErrorKind::NotADirectory));
    }
    let listing = fs::read_dir(path)?;
    let current = fs::symlink_metadata(path)?;
    let id = DirId(observed.dev(), observed.ino());
    if !current.is_dir() || DirId(current.dev(), current.ino()) != id {
        return Err(Error::other("directory changed while opening"));
    }
    Ok((LsReadDir::from_std(listing), id))
}

#[cfg(all(test, feature = "vnfs", target_os = "linux"))]
#[test]
fn recursive_resume_rejects_a_replaced_directory_symlink() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("pending");
    fs::create_dir(&child).unwrap();
    assert!(open_pending_recursive_dir(&child).is_ok());

    fs::remove_dir(&child).unwrap();
    std::os::unix::fs::symlink(root.path(), &child).unwrap();
    assert_eq!(
        open_pending_recursive_dir(&child).err().unwrap().kind(),
        ErrorKind::NotADirectory
    );
}

/// Recursively traverse directories using an explicit stack.
///
/// This avoids deep recursive call chains while preserving GNU-style
/// directory traversal order and ancestor detection.
fn enter_directory<O: LsOutput>(
    path_data: &PathData,
    read_dir: LsReadDir,
    config: &Config,
    id: Option<DirId>,
    listed_ancestors: &mut FxHashSet<DirId>,
    output: &mut O,
    entries: &mut Vec<PathData>,
) -> UResult<()> {
    struct StackEntry {
        path: PathBuf,
        command_line: bool,
        is_first: bool,
        id: Option<DirId>, // None on the base case.
    }

    /// Controls inode freeing precisely in the loop, so we correctly thread
    /// cycle detection and inode discarding.
    enum StackItem {
        Enter(StackEntry),
        Exit(DirId),
    }

    let mut stack = Vec::new();
    let mut current = Some(StackItem::Enter(StackEntry {
        path: path_data.path().to_path_buf(),
        command_line: path_data.command_line,
        is_first: true,
        id: None,
    }));
    let mut initial_read_dir = Some(read_dir);

    while let Some(entry) = current.take().or_else(|| stack.pop()) {
        let entry = match entry {
            StackItem::Exit(id) => {
                listed_ancestors.remove(&id);
                continue;
            }
            StackItem::Enter(entry) => entry,
        };

        // Check for duplicates at entry time, so we can reliably track cycles.
        if !entry.is_first && entry.id.is_some_and(|id| !listed_ancestors.insert(id)) {
            output.flush()?;
            show!(LsError::AlreadyListedError(entry.path.clone()));
            continue;
        }

        // Register clean-up now.
        if let Some(id) = entry.id {
            stack.push(StackItem::Exit(id));
        }

        let path_data = PathData::new(
            entry.path.as_path().into(),
            None,
            None,
            config,
            entry.command_line,
            false,
        );

        let mut current_read_dir = if entry.is_first {
            initial_read_dir
                .take()
                .expect("initial read_dir is present for first entry")
        } else {
            match open_dir(&entry.path, config) {
                Err(err) => {
                    output.flush()?;
                    show!(LsError::IOErrorContext(
                        entry.path.clone(),
                        err,
                        entry.command_line,
                    ));
                    continue;
                }
                Ok(rd) => rd,
            }
        };

        if !entry.is_first {
            output.write_dir_header(&path_data, config, false)?;
        }

        collect_directory_entries(entries, &path_data, config, output, &mut current_read_dir)?;
        write_directory_entries(entries, config, output)?;

        if config.recursive {
            let in_dot = entry.path.as_os_str() == ".";
            for child in entries
                .iter()
                .filter(|p| {
                    p.file_type().is_some_and(|file_type| file_type.is_dir()) && !p.is_dot_dir
                })
                .rev()
            {
                // Entries of "." have bare names; put the "./" back for the header.
                let child_path = if in_dot {
                    entry.path.join(child.file_name())
                } else {
                    child.path().to_path_buf()
                };
                let child_must_dereference = child.must_dereference;
                let child_command_line = child.command_line;

                let info = match FileInformation::from_path(&child_path, child_must_dereference) {
                    Ok(info) => info,
                    Err(err) => {
                        output.flush()?;
                        show!(LsError::IOErrorContext(
                            child_path.clone(),
                            err,
                            child_command_line,
                        ));
                        continue;
                    }
                };
                stack.push(StackItem::Enter(StackEntry {
                    path: child_path,
                    command_line: child_command_line,
                    is_first: false,
                    id: Some(DirId::new(&info)),
                }));
            }
        }
    }

    // Pop base case
    if let Some(ref id) = id {
        listed_ancestors.remove(id);
    }

    Ok(())
}

/// Lists files and directories with text output to stdout.
///
/// This is the standard ls entry point that formats output as text.
/// It uses [`list_with_output`] internally with a text formatter.
pub fn list(locs: Vec<&Path>, config: &Config) -> UResult<()> {
    let mut output = TextOutput::new(config);
    list_with_output(locs, config, &mut output)
}

/// Borrowed sort inputs keep metadata lazy for name/version/extension sorts.
trait SortEntry {
    fn sort_name(&self) -> &OsStr;
    fn sort_path(&self) -> &Path;
    fn sort_file_name(&self) -> &OsStr {
        self.sort_name()
    }
    fn sort_size(&self) -> Option<u64>;
    fn sort_time(&self, field: uucore::fsext::MetadataTimeField) -> Option<SystemTime>;
}

impl SortEntry for PathData<'_> {
    fn sort_name(&self) -> &OsStr {
        self.display_name()
    }
    fn sort_path(&self) -> &Path {
        self.path()
    }
    fn sort_file_name(&self) -> &OsStr {
        self.file_name()
    }
    fn sort_size(&self) -> Option<u64> {
        self.metadata().and_then(LsMeta::len)
    }
    fn sort_time(&self, field: uucore::fsext::MetadataTimeField) -> Option<SystemTime> {
        self.metadata()
            .and_then(|metadata| ls_time(metadata, field))
    }
}

#[cfg(all(feature = "vnfs", target_os = "linux"))]
impl SortEntry for VnfsDirEntry {
    fn sort_name(&self) -> &OsStr {
        self.file_name().unwrap_or_default()
    }
    fn sort_path(&self) -> &Path {
        self.path()
    }
    fn sort_size(&self) -> Option<u64> {
        self.attrs().len()
    }
    fn sort_time(&self, field: uucore::fsext::MetadataTimeField) -> Option<SystemTime> {
        use uucore::fsext::MetadataTimeField;
        match field {
            MetadataTimeField::Modification => self.attrs().modified(),
            MetadataTimeField::Access => self.attrs().accessed(),
            MetadataTimeField::Change => self.attrs().changed(),
            MetadataTimeField::Birth => None,
        }
    }
}

fn entry_order<E: SortEntry>(config: &Config) -> impl Fn(&E, &E) -> Ordering + '_ {
    let use_locale = uucore::i18n::collator::should_use_locale_collation();
    move |a, b| {
        let name_cmp = || {
            if use_locale {
                uucore::i18n::collator::locale_cmp(
                    os_str_as_bytes_lossy(a.sort_name()).as_ref(),
                    os_str_as_bytes_lossy(b.sort_name()).as_ref(),
                )
            } else {
                a.sort_name().cmp(b.sort_name())
            }
        };
        match config.sort {
            Sort::Time => b
                .sort_time(config.time)
                .unwrap_or(UNIX_EPOCH)
                .cmp(&a.sort_time(config.time).unwrap_or(UNIX_EPOCH))
                .then_with(name_cmp),
            Sort::Size => b
                .sort_size()
                .cmp(&a.sort_size())
                .then(a.sort_file_name().cmp(b.sort_file_name())),
            Sort::Name => name_cmp(),
            Sort::Version => version_cmp(
                os_str_as_bytes_lossy(a.sort_name()).as_ref(),
                os_str_as_bytes_lossy(b.sort_name()).as_ref(),
            )
            .then(a.sort_path().cmp(b.sort_path())),
            Sort::Extension => {
                let [ext_a, ext_b] = [a, b].map(|p| {
                    let name = p.sort_name().as_encoded_bytes();
                    &name[name.iter().rposition(|&c| c == b'.').unwrap_or(name.len())..]
                });
                ext_a.cmp(ext_b).then_with(name_cmp)
            }
            Sort::Width => a
                .sort_name()
                .len()
                .cmp(&b.sort_name().len())
                .then(a.sort_name().cmp(b.sort_name())),
            Sort::None => Ordering::Equal,
        }
    }
}

fn cached_directory(
    cache: &mut std::collections::HashMap<PathBuf, bool>,
    key: &Path,
    lookup: impl FnOnce() -> bool,
) -> bool {
    if let Some(&directory) = cache.get(key) {
        return directory;
    }
    let directory = lookup();
    cache.insert(key.to_path_buf(), directory);
    directory
}

fn sort_entries(entries: &mut [PathData], config: &Config) {
    if config.sort != Sort::None {
        entries.sort_unstable_by(entry_order(config));
    }
    if config.reverse && config.sort != Sort::None {
        entries.reverse();
    }
    if config.group_directories_first && config.sort != Sort::None {
        let mut followed = std::collections::HashMap::new();
        entries.sort_by_key(|entry| {
            let kind = if entry.must_dereference {
                entry.file_type()
            } else {
                entry
                    .ft
                    .get()
                    .and_then(Option::as_ref)
                    .map(|kind| &kind.display)
            };
            !match kind {
                Some(kind) if entry.must_dereference || !kind.is_symlink() => kind.is_dir(),
                _ => cached_directory(&mut followed, entry.path(), || {
                    get_metadata_with_deref_opt(entry.path(), true).is_ok_and(|m| m.is_dir())
                }),
            }
        });
    }
}

#[cfg(all(feature = "vnfs", target_os = "linux"))]
/// Apply the same ordering to already fetched entries; resolve only symlink
/// directory grouping through the kernel, once per name in this sort scope.
pub(crate) fn vf_entry_order<'a>(
    config: &'a Config,
    mapper: &'a vnfs::helpers::PathMapper,
) -> impl FnMut(&VnfsDirEntry, &VnfsDirEntry) -> Ordering + 'a {
    let compare = entry_order(config);
    let mut followed = std::collections::HashMap::new();
    let mut parent = None;
    move |a, b| {
        let order = compare(a, b);
        let order = if config.reverse {
            order.reverse()
        } else {
            order
        };
        if config.group_directories_first && config.sort != Sort::None {
            if parent.as_deref() != a.path().parent() {
                followed.clear();
                parent = a.path().parent().map(Path::to_path_buf);
            }
            let mut directory = |entry: &VnfsDirEntry| {
                if !entry.attrs().is_symlink() {
                    return entry.attrs().is_dir();
                }
                cached_directory(&mut followed, entry.path(), || {
                    mapper
                        .local_path(entry.path())
                        .ok()
                        .and_then(|path| get_metadata_with_deref_opt(&path, true).ok())
                        .is_some_and(|metadata| metadata.is_dir())
                })
            };
            (!directory(a)).cmp(&!directory(b)).then(order)
        } else {
            order
        }
    }
}

fn ls_time(md: &LsMeta, md_time: uucore::fsext::MetadataTimeField) -> Option<SystemTime> {
    use uucore::fsext::MetadataTimeField;
    match md_time {
        MetadataTimeField::Change => md.ctime(),
        MetadataTimeField::Modification => md.mtime(),
        MetadataTimeField::Access => md.atime(),
        MetadataTimeField::Birth => md.as_std_metadata().and_then(|m| m.created().ok()),
    }
}

/// Open a directory for listing, routing NFS targets through the vectorized
/// backend when enabled.
#[cfg_attr(
    not(all(feature = "vnfs", target_os = "linux")),
    allow(unused_variables)
)]
fn open_dir(path: &Path, config: &Config) -> std::io::Result<LsReadDir> {
    #[cfg(all(feature = "vnfs", target_os = "linux"))]
    if let Ok(Some(rd)) = nfs::try_open_vf(path, config) {
        return Ok(rd);
    }
    fs::read_dir(path).map(LsReadDir::from_std)
}

fn get_metadata_with_deref_opt(p_buf: &Path, dereference: bool) -> std::io::Result<LsMeta> {
    LsMeta::from_path(p_buf, dereference)
}

/// Allocated size before block scaling.
fn get_block_bytes(md: &LsMeta) -> u64 {
    /* GNU ls will display sizes in terms of block size
       md.len() will differ from this value when the file has some holes
    */
    #[cfg(unix)]
    {
        if md.file_type().is_char_device() || md.file_type().is_block_device() {
            0u64
        } else {
            md.blocks() * 512
        }
    }
    #[cfg(not(unix))]
    {
        // no way to get block size for windows, fall-back to file size
        md.len().expect("standard metadata always supplies size")
    }
}

/// Scale an allocated size in bytes to `config.block_size`.
///
/// A partly used block still occupies a whole block, so the division rounds
/// up: with `--block-size=1000`, 4096 allocated bytes are five blocks, not
/// four. `-h`/`--si` keep the byte count, which the human-readable formatter
/// scales itself.
#[cfg_attr(not(unix), allow(unused_variables))]
fn scale_block_bytes(bytes: u64, config: &Config) -> u64 {
    #[cfg(unix)]
    {
        use uucore::format::human::SizeFormat;

        match config.size_format {
            SizeFormat::Binary | SizeFormat::Decimal => bytes,
            SizeFormat::Bytes => bytes.div_ceil(config.block_size),
        }
    }
    // On non-unix `get_block_bytes` falls back to the file size rather than an
    // allocation figure, which was never scaled here. Left as it was.
    #[cfg(not(unix))]
    {
        bytes
    }
}

fn get_block_size(md: &LsMeta, config: &Config) -> u64 {
    scale_block_bytes(get_block_bytes(md), config)
}

#[cfg(unix)]
fn file_is_executable(md: &LsMeta) -> bool {
    // Mode always returns u32, but the flags might not be, based on the platform
    // e.g. linux has u32, mac has u16.
    // S_IXUSR -> user has execute permission
    // S_IXGRP -> group has execute permission
    // S_IXOTH -> other users have execute permission
    #[allow(clippy::unnecessary_cast)]
    return md.mode() & ((S_IXUSR | S_IXGRP | S_IXOTH) as u32) != 0;
}

/// This returns the `SELinux` security context as UTF8 `String`.
/// In the long term this should be changed to [`OsStr`], see discussions at #2621/#2656
#[cfg_attr(
    not(any(
        all(feature = "selinux", any(target_os = "linux", target_os = "android")),
        all(feature = "smack", target_os = "linux")
    )),
    allow(unused_variables)
)]
fn get_security_context<'a>(
    path: &'a Path,
    must_dereference: bool,
    config: &'a Config,
) -> Cow<'a, str> {
    static SUBSTITUTE_STRING: &str = "?";

    #[cfg(all(feature = "selinux", any(target_os = "linux", target_os = "android")))]
    if config.selinux_supported {
        use uucore::show_warning;

        match selinux::SecurityContext::of_path(path, must_dereference, false) {
            Err(_r) => {
                // TODO: show the actual reason why it failed
                show_warning!(
                    "{}",
                    translate!(
                        "ls-warning-failed-to-get-security-context",
                        "path" => path.quote()
                    )
                );
                return Cow::Borrowed(SUBSTITUTE_STRING);
            }
            Ok(None) => return Cow::Borrowed(SUBSTITUTE_STRING),
            Ok(Some(context)) => {
                let context = context.as_bytes();

                let context = context.strip_suffix(&[0]).unwrap_or(context);

                let res: String = match str::from_utf8(context) {
                    Ok(s) => s.to_string(),
                    Err(e) => {
                        show_warning!(
                            "{}",
                            translate!(
                                "ls-warning-getting-security-context",
                                "path" => path.quote(),
                                "error" => e
                            )
                        );
                        String::from_utf8_lossy(context).into_owned()
                    }
                };

                return Cow::Owned(res);
            }
        }
    }

    #[cfg(all(feature = "smack", target_os = "linux"))]
    if config.smack_supported {
        // For SMACK, use the path to get the label
        // If must_dereference is true, we follow the symlink
        let target_path = if must_dereference {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        };

        return uucore::smack::get_smack_label_for_path(&target_path)
            .map_or(Cow::Borrowed(SUBSTITUTE_STRING), Cow::Owned);
    }

    Cow::Borrowed(SUBSTITUTE_STRING)
}

#[cfg(test)]
mod shared_order_tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct NameOnly(&'static str);
    impl SortEntry for NameOnly {
        fn sort_name(&self) -> &OsStr {
            OsStr::new(self.0)
        }
        fn sort_path(&self) -> &Path {
            Path::new(self.0)
        }
        fn sort_size(&self) -> Option<u64> {
            panic!("filename sort fetched size")
        }
        fn sort_time(&self, _: uucore::fsext::MetadataTimeField) -> Option<SystemTime> {
            panic!("filename sort fetched a timestamp")
        }
    }

    #[test]
    fn filename_sort_modes_keep_metadata_lazy() {
        let matches = uu_app().get_matches_from(["ls", "-1"]);
        let mut config = Config::from(&matches, None).unwrap();
        for (sort, expected) in [
            (Sort::Name, ["a10.txt", "a2.rs", "b"]),
            (Sort::Version, ["a2.rs", "a10.txt", "b"]),
            (Sort::Extension, ["b", "a2.rs", "a10.txt"]),
            (Sort::Width, ["b", "a2.rs", "a10.txt"]),
            (Sort::None, ["a10.txt", "a2.rs", "b"]),
        ] {
            config.sort = sort;
            let mut entries = ["a10.txt", "a2.rs", "b"].map(NameOnly);
            entries.sort_by(entry_order(&config));
            assert_eq!(entries.map(|entry| entry.0), expected);
        }
    }
}

#[cfg(all(test, feature = "vnfs", target_os = "linux"))]
mod vfsi_output_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use vnfs::ScalarExt;
    use vnfs::directory::Attributes;

    #[test]
    #[ignore = "requires VNFS_IMPL=nfs and VNFS_LS_TEST_DIR on a writable NFS mount"]
    fn recursive_headers_keep_operand_metadata_only_on_the_root() {
        #[derive(Default)]
        struct Headers(Vec<EntryInfo>);
        impl LsOutput for Headers {
            fn write_dir_header(
                &mut self,
                directory: &PathData,
                config: &Config,
                first: bool,
            ) -> UResult<()> {
                assert_eq!(first, self.0.is_empty());
                self.0.push(directory.to_entry_info(config));
                Ok(())
            }
        }

        let tree = tempfile::tempdir_in(std::env::var_os("VNFS_LS_TEST_DIR").unwrap()).unwrap();
        let child = tree.path().join("child");
        fs::create_dir(&child).unwrap();
        let config = Config::from(&uu_app().get_matches_from(["ls", "-RH"]), None).unwrap();
        let root = PathData::new(tree.path().into(), None, None, &config, true, false);
        let mut headers = Headers::default();
        assert!(list_recursive_vf(&root, &config, &mut headers, 0, true).unwrap());
        let [first, second] = headers.0.as_slice() else {
            panic!("expected root and child headers");
        };
        assert_eq!(first.display_name, tree.path().as_os_str());
        assert!(first.command_line && first.must_dereference);
        assert_eq!(second.path, child);
        assert!(!second.command_line && !second.must_dereference);
    }

    #[test]
    fn dot_listing_keeps_bare_entry_paths() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), b"fixture").unwrap();
        let backend = vnfs::posix::Posix::new(root.path()).unwrap();
        let mut listing = LsReadDir::from_vf(backend.list_with("/", Attributes::MODE).unwrap());
        let config = Config::from(&uu_app().get_matches_from(["ls", "-R"]), None).unwrap();
        let dir = PathData::new(Path::new(".").into(), None, None, &config, true, false);
        let mut entries = Vec::new();
        let mut output = StreamingOutput::new();
        collect_directory_entries(&mut entries, &dir, &config, &mut output, &mut listing).unwrap();
        assert_eq!(entries[0].path().as_os_str(), OsStr::new("file"));
    }

    #[test]
    fn streaming_output_preserves_standard_full_metadata() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, b"fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let fs = vnfs::posix::Posix::new(root.path()).unwrap();
        let attrs = fs.list_with("/", Attributes::MODE).unwrap().pop().unwrap();
        assert_eq!(attrs.attrs().len(), None);
        let matches = uu_app().get_matches_from(["ls"]);
        let config = Config::from(&matches, None).unwrap();
        let data = PathData::from_vf(path, "file".into(), attrs, &config);
        let mut output = StreamingOutput::new();
        write_directory_entries(&[data], &config, &mut output).unwrap();

        let entry = &output.entries()[0];
        let file_type: FileType = entry.file_type.unwrap();
        let metadata: &Metadata = entry.metadata.as_ref().unwrap();
        assert!(file_type.is_file());
        assert_eq!(entry.size(), Some(7));
        assert_eq!(metadata.permissions().mode() & 0o777, 0o640);
    }
}
