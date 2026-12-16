#pragma once

#include "HardwareInfo.h"

#include <QHash>
#include <QList>
#include <QProcessEnvironment>
#include <QString>
#include <QStringList>
#include <QVariantMap>

#include <optional>

class QUrl;

// Where a runner's switch or choice shows on Game settings: its category in the rail, in this order
// ("category" in the catalog). A row without one, or with one this launcher does not know, is Other.
enum class SettingCategory { Graphics, Performance, Display, Controls, Gameplay, Console, Other };
namespace SettingCategories {
SettingCategory fromName(const QString& name);
QString label(SettingCategory category); // "Graphics"
}

// A runner is a program that can run a game for the launcher: a third-party port that
// we start as a separate program (we never link or copy their code). The list is curated in
// runners/catalog.json (RunnerCatalog: fetched from main, cached, built in as the fallback): every
// third-party runner is pinned to one release asset (with its SHA-256) or one commit, which
// is what a fresh install takes. "Update available" is either a pin this launcher moved or a newer
// release or commit the runner's own repository has (RunnerUpdate); a check never offers a downgrade.
//
//   const RunnerSpec* r = Runners::find(QStringLiteral("victory-lite"));
//   QStringList args = r->expand(r->launchArgs, {{"gameDir", game.folder()}});
struct RunnerSpec {
    enum class Vendor { Any, Amd, Nvidia };
    // How a runner gets onto the PC. `BuiltIn` is a Core the launcher talks to: nothing to install, it
    // answers --version/--control-pipe/--progress-json and runs the game inside the launcher's own view.
    // No curated runner is one today (Runners::kProtocolCore is a development hook).
    enum class Install { BuiltIn, ReleaseAsset, BuildFromSource };
    // How a run is asked to stop before the tree is killed: our control pipe, WM_CLOSE to its
    // top-level window, WM_SYSCOMMAND SC_CLOSE to it (for programs that ignore WM_CLOSE), or nothing.
    // On X11 both window requests are WM_DELETE_WINDOW.
    enum class Stop { ControlPipe, CloseWindow, SysCommandClose, Kill };
    // How a pre-cache run is cancelled before it is killed: kill at once, or close its stdin (it
    // drains, saves and exits).
    enum class PrecacheCancel { Kill, CloseStdin };
    // How its game window ends up in the in-game view: it opens itself inside our host (--host-hwnd),
    // we reparent its top-level window into the host, or it stays a separate window with our bar docked.
    enum class Embed { HostHandle, Reparent, Docked };

    QString id;
    QString name;            // "VIctory (7900 XTX)"
    QString repo;            // "owner/name" on its forge; empty for a runner with no Git home
    // The forge repo is on, as its web root: empty for GitHub, else a Gitea or Forgejo server
    // ("https://git.gtahub.st"), whose REST API is <forge>/api/v1
    QString forge;
    QString author;          // who makes it, when repo cannot say ("the Whiplash team"); empty: repo's owner
    // Where people get it from (the catalog's "source"): its repository on GitHub, a Fluxer or Discord
    // server its author shares it on, or another website, with a public page there when one is known. A file XSEmu's
    // own download mirror keeps a copy of is named by where it was shared, never by the mirror. Only a
    // GitHub source gets what is GitHub's (its releases, "Asked GitHub").
    struct Source {
        enum class Kind { None, GitHub, Fluxer, Discord, Website };
        Kind kind = Kind::None;
        QString label; // the place as people read it after "From": "GitHub", "Fluxer", "Discord", "the community mirror"
        QString url;   // a public page there; empty when none is known
    };
    Source source;
    bool fromGitHub() const { return source.kind == Source::Kind::GitHub; }
    QString fromLabel() const; // "From GitHub", "From Fluxer", "From Discord"; empty when it names no source
    QString badge;           // "AMD", "Vendor-neutral · tuned on RTX 5080"; empty: none
    Vendor recommendFor = Vendor::Any; // the GPU vendor the recommendation picks it for
    QList<Vendor> recommendAlsoFor;    // more vendors it is picked for (on Linux, from linuxBuild.recommendFor)
    bool recommendedFor(Vendor v) const { return recommendFor == v || recommendAlsoFor.contains(v); }
    QString recommendWhy;    // why, as a clause: "it was tuned on an RTX 5080"
    QString summary;         // one line for the picker
    QString licence;         // SPDX id of the runner's licence
    QString note;            // behaviour the user must know about (licence handling); empty: none
    // What its author says the PC needs for it to work as meant, shown on its card, before it installs
    // and, when the recommendation passes it over for that, as the reason; empty: none
    QString disclaimer;
    // The licences and terms what installing and running it puts on the PC come under (the catalog's
    // "terms"): its own first, then each third-party part its package carries, the launcher fetches for
    // it, its build downloads or it downloads itself. The player accepts them before the launcher
    // installs, updates or adopts it (RunnerManager::termsAccepted); empty: nothing to accept.
    struct Term {
        enum class From { Runner, Package, Fetch, Build, Runtime };
        QString name;    // "NVIDIA DLSS 310.9.16"
        QString licence; // "NVIDIA RTX SDKs License"; "unknown" when nobody knows it
        QString url;     // its full text; empty exactly when the licence is unknown
        From from = From::Package;
        QString note;    // what it is or when it applies; empty: nothing to add
        bool unknown() const { return licence == QLatin1String("unknown"); }
    };
    QList<Term> terms;
    // What an acceptance is of: every part's name and licence, in any order, as a SHA-256 in hex. A new
    // part or other terms change it; a moved link or another note does not. Empty when there are none.
    QString termsKey() const;
    // The id of the runner that took this one's place. A copy already installed keeps running, but
    // nothing installs, repairs or updates this one any more and the recommendation passes it over.
    QString replacedBy;
    // Why the runner can no longer be installed though nothing took its place (its home is gone), as a
    // sentence people read. Like replacedBy, a copy already installed keeps running and keeps its saves,
    // but nothing installs, repairs or updates it any more and the recommendation passes it over.
    QString withdrawn;
    // Replaced or withdrawn: nothing installs, repairs or updates it any more.
    bool retired() const { return !replacedBy.isEmpty() || !withdrawn.isEmpty(); }
    // Why it can no longer be installed, as a sentence; empty while it can.
    QString retiredReason() const;
    // The only console preset the runner can use ("anaconda" or "lockhart"); empty when it accepts
    // either. A game that runs with it starts as that console whatever the settings say.
    QString consoleOnly;
    bool custom = false;
    // How the runner fares on Linux, where a Windows program runs through Proton or Wine
    // (WineLauncher, docs/launcher-linux.md): not at all (not installable there), experimental
    // (installable, with a warning) or supported. Specs the launcher makes itself (the protocol Core,
    // a test's stand-in) run as they are, so the default is Supported; a catalog entry without a
    // "linux" block, and a custom runner, are None.
    enum class LinuxSupport { None, Experimental, Supported };
    // What a runner is on Linux, from the catalog's "linux" block. Its own pin (a Linux package of the
    // same runner) replaces the Windows one there; the rest says how its prefix is made and run.
    struct LinuxBuild {
        LinuxSupport support = LinuxSupport::Supported;
        QString note;        // why it is experimental or not available, or what to know; shown on its card
        QString releaseTag;  // its own pin, all four or none: the release, the asset, its SHA-256
        QString assetName;
        QString assetSha256;
        QString assetUrl;    //   empty: the forge's release URL
        QString executable;  //   empty: the Windows one
        QList<QPair<QString, QString>> fileSha256;
        QList<Vendor> recommendFor; // the GPU vendors the recommendation picks it for there; empty: none
        // A file put into the prefix once, from a pinned download (a cabinet's member when cabMember is
        // set): to is under drive_c, and it replaces only a file there whose SHA-256 is in replaces, or a
        // missing one when replaces is empty.
        struct PrefixFile {
            QString url;
            QString sha256;
            QString cabMember;
            QString to;
            QStringList replaces;
        };
        QStringList winetricks;         // verbs run once in the runner's prefix, in order
        QList<PrefixFile> prefixFiles;  // after the verbs
        QList<QPair<QString, QString>> environment;       // set for every Wine run (host paths, tokens allowed)
        QList<QPair<QString, QString>> nvidiaEnvironment; // and on an NVIDIA GPU
        QList<QPair<QString, QString>> amdEnvironment;    // and on an AMD GPU
        QStringList skipSetup;          // setup step keys that mean nothing under Wine (a Windows driver profile)
        bool hasOwnPin() const { return !assetName.isEmpty(); }
    };
    LinuxBuild linuxBuild;
    // The launcher's own copy in runners\<id>, even while an adopted install runs from its own folder:
    // what an install or update of an adopted runner writes into.
    bool launcherCopy = false;

    Install install = Install::BuiltIn;
    // ReleaseAsset, and BuildFromSource from a source archive (no commit: a runner with no Git home,
    // whose source is mirrored as one archive per version, built in the archive's root)
    QString releaseTag;      //   the pinned tag or version
    QString assetName;       //   its asset file name (zip, tar.gz or standalone exe)
    QString assetSha256;     //   lowercase hex of the asset; a download that does not match is deleted
    QString assetUrl;        //   download URL, {tag} for releaseTag; empty: the forge's release URL
    QList<QPair<QString, QString>> fileSha256; // files inside the unpacked asset that must match
    QList<QPair<QString, QString>> copyFiles;  // {from, to} inside the unpacked asset
    QString commit;          // BuildFromSource from Git: the pinned commit SHA
    QString tree;            //   its tree id, checked after the checkout; empty: the commit alone is checked
    QString localSource;     // BuildFromSource from a local folder: canonical path; empty: GitHub clone
    bool isLocal() const { return !localSource.isEmpty(); }
    // Key of this runner's entry in AppSettings::customRunners(): the repository
    // for a GitHub source build, the folder for a local one. Empty when built in.
    QString settingsKey() const
    {
        if (!custom)
            return {};
        return isLocal() ? QStringLiteral("local:") + localSource.toLower() : repo.toLower();
    }
    QStringList remotes;     //   fetched from in order until one has the pin; empty: cloneUrl()
    // Other homes of the same repository, tried in order when its own forge fails (a network error, a
    // timeout, any HTTP error such as 404, 451 or a 5xx): a copy kept in sync elsewhere, such as the one
    // on the community mirror. They serve the same releases and commits, so a download, a clone or an update
    // check from one is held to the same pins (assetSha256, fileSha256, commit, tree).
    struct Mirror {
        QString forge;    // its web root: empty for GitHub, else a Gitea or Forgejo server
        QString repo;     // "owner/name" there
        QString assetUrl; // where it serves the asset when not at its release download URL ({tag}); empty: there
    };
    QList<Mirror> mirrors;
    QStringList toolchains;  //   bootstrapped first, in order: "git", "msvc" (VS C++ build tools), "rust"
    struct Fetch {
        QString url;
        QString sha256;        // of the file put at to (the member, when one is named)
        QString to;            // relative to the checkout, or for a release to the unpacked package's root
        QString member;        // a path inside the zip archive at url to take; empty: url is the file
        QString archiveSha256; // of the archive at url, when member is named
    };
    // Files the build needs that the repository does not carry, or that a release package leaves for
    // its own script to download (a file the package already has at to is kept)
    QList<Fetch> fetches;
    QList<QStringList> buildSteps; // commands run in the checkout, each {program, args...}
    QList<QPair<QString, QString>> artifacts; // {built file relative to the target dir, file in bin}
    QString executable;      // the runner's program, relative to its install dir
    QString buildNote;       // shown before a source build starts
    // A file the program needs beside its executable on Windows 10 and older, where Windows' own
    // Direct3D 12 stops at shader model 6.5 (relative to its install dir), and where to get it.
    QString runtimeFile;
    QString runtimeHint;
    // Run the staged executable with these arguments to fetch runtimeFile before publishing it.
    // Empty when the fork has no getter; runtimeFetchFromNuget then uses the launcher's own fetch.
    QStringList runtimeFetchArgs;
    bool runtimeFetchFromNuget = false;

    // Tokens in arguments and environment: {gameDir} {gameExe} {gameExeDir} {titleId} {console}
    // ("series-s"/"series-x") {consoleType} ("lockhart"/"anaconda", as xcl.toml names them)
    // {consoleModel} ("series_s"/"series_x")
    // {seriesS} ("--series-s" for a Series S, else nothing) {runnerDir} (runners\<id>) {installDir}
    // {cacheDir} {jobs} {hostHwnd}. An argument that comes out empty is left out.
    QStringList launchArgs;
    QList<QPair<QString, QString>> environment; // set for runs and pre-cache runs
    QStringList clearEnvironment; // never passed on from the launcher's own environment
    // A switch on the runner's card: while on it adds environment to its runs and pre-cache runs and
    // arguments to its runs; while off it adds offArguments to its runs (for a program that keeps a
    // choice of its own, which only an argument either way overrides).
    struct Option {
        QString key;         // "ambient", as AppSettings::runnerOptions keeps it
        QString label;       // "Author's ambient light"
        QString description; // one line under it
        bool on = false;     // the default
        QList<QPair<QString, QString>> environment;
        QStringList arguments;
        QStringList offArguments;
        SettingCategory category = SettingCategory::Other; // where Game settings shows it
    };
    QList<Option> options;
    // A choice one title needs and the runner reads for that game's runs only, offered on Game
    // details: one environment variable, or launch arguments with {value} in them. values[0] is
    // empty and means the runner's own default, so nothing is set; a stored choice the runner does
    // not declare is ignored. AppSettings::gameOverrides keeps it under key.
    struct Setting {
        QString key;           // "output"
        QString label;         // "Output size"
        QString description;   // one line, shown when the row is hovered
        QStringList labels;    // {"Default (the title's)", "720p", ...}
        QStringList values;    // {"", "1280x720", ...}
        QString variable;      // the environment variable it is set as, or
        QStringList arguments; // the arguments it is added as; {value} becomes the value
        // arguments for the runner itself, put before any the game gets (from a switch's "--" on)
        // whatever the order; {value} becomes the value. Launchers older than this field ignore it.
        QStringList runnerArguments;
        SettingCategory category = SettingCategory::Other; // where Game settings shows it
    };
    QList<Setting> settings;
    // Something the runner needs on this PC before a game plays as meant, which its own program or
    // script does (a driver setting it writes once): RunnerSetup runs it, keeps its answer and runs
    // it as administrator only after the player agreed (RunnerSetup.h).
    struct SetupStep {
        // What one run of a command answered, by its exit code.
        enum class Outcome { Done, NotDone, NeedsAdmin, Failed, NotApplicable };
        // When the step may run as administrator, always after the player agreed: never, once the
        // command answered NeedsAdmin, or from the start (a script that only works as one).
        enum class Elevate { Never, NeedsAdmin, Always };
        struct Command {
            QStringList args;
            QHash<int, Outcome> exitCodes; // a code not listed is Failed
            Outcome outcome(int exitCode) const { return exitCodes.value(exitCode, Outcome::Failed); }
        };
        QString key;         // "nvidiaProfile", as RunnerSetup keeps its answer
        QString label;       // "NVIDIA driver profile"
        QString description; // what it does and why the runner needs it
        QString action;      // the button: "Set NVIDIA driver profile"
        QString undoAction;  // the undo button: "Remove NVIDIA driver profile"; empty with no undo
        Vendor gpu = Vendor::Any; // it applies to a PC with this GPU vendor only (or one not known yet)
        QString program;     // inside the install; empty: the runner's executable. A .ps1 runs through Windows PowerShell
        std::optional<Command> check; // a read-only check as the player; without it apply as the player is the check
        Command apply;
        std::optional<Command> undo;
        Elevate elevate = Elevate::Never;
        bool checkEveryPlay = false; // checked again before every Play once done (a cheap check)
        QStringList state; // files inside the install it writes and its undo reads back; they follow the copy that runs
    };
    QList<SetupStep> setup;
    // What a key does in the game, for the runner's page ("F10", "the settings menu").
    struct GameKey {
        QString keys;
        QString action;
    };
    QList<GameKey> keys;
    struct PrecacheStep {
        QStringList args;
        QString parser;      // ProgressParsers id
        bool check = false;  // prints how much is waiting; 0 skips the steps after it
        PrecacheCancel cancel = PrecacheCancel::Kill;
        QString label;       // what the step does, for the Warm-up page ("Building pipelines")
        QStringList needs;   // files (tokens allowed) that must exist and be non-empty; else this step and the rest are skipped
        QString nothingNote; // why there is nothing to do when the check finds nothing or needs are missing
        // A full ("rebuild") pass runs these instead of args when set; empty means args.
        // For a used-list warm-up this is the whole set again, not just what earlier runs drew.
        QStringList rebuildArgs;
        QStringList argsFor(bool full) const { return full && !rebuildArgs.isEmpty() ? rebuildArgs : args; }
    };
    QList<PrecacheStep> precache; // third-party steps; Core uses its built-in warm-up protocol
    QString precacheMethod;
    QString precacheNote;    // what to know before a pre-cache (when it has work, what it needs)
    quint64 recommendMinRamBytes = 0; // the recommendation needs this much RAM to pick it
    // A runner tuned for a GPU with little VRAM is picked by the card's VRAM, not its vendor: this
    // window (0 on either end: open) is where the recommendation prefers it over the vendor forks.
    quint64 recommendMinVramBytes = 0;
    quint64 recommendMaxVramBytes = 0;
    // Its tuning assumes mesh shaders and shader model 6.6, so the recommendation only offers it for a
    // GPU that has them (Runners::gpuRunsMeshShaders): a 4 GB Pascal card cannot draw the world at all.
    bool recommendNeedsMeshShaders = false;
    // Its memory model needs Direct3D 12 GPU upload heaps, so the recommendation offers it only where
    // they can be had (Runners::gpuUploadHeapsProblem) and otherwise names the disclaimer as the reason.
    bool recommendNeedsGpuUploadHeaps = false;
    QString cacheDir;        // its shader/pipeline cache (tokens allowed); empty: unknown
    // Versions known not to run games as meant (a package that shipped without its files): a copy at one
    // is offered the pin as an update, and Play and Warm-up refuse it until it is updated.
    QStringList brokenVersions;
    // Versions older than the pin whose tags sort above it, as when a repository changes its tag scheme:
    // a copy at one is offered the pin as an update, and unlike a broken version it still plays.
    QStringList supersededVersions;
    // Folders holding what one installed version made, inside {runnerDir}/ or {installDir}/: emptied
    // before a run or pre-cache when the installed version is not the one that last ran.
    QStringList clearOnVersionChange;
    // A config file written as TOML before every run and every pre-cache step, so the program finds
    // it wherever the runner is now: [paths] key = value for each entry (tokens allowed).
    struct ConfigPath {
        QString key;         // "cache_dir"
        QString value;       // "{runnerDir}/cache"
        bool create = false; // the folder is made before the run
    };
    QString configFile;      // tokens allowed; empty: none
    QList<ConfigPath> configPaths;
    // A settings file another runner keeps, copied into this one's before its first run or pre-cache
    // while this one has none: each line whose name starts with oldPrefix gets newPrefix instead, the
    // rest is copied as it is. The other runner's file is only read.
    struct SettingsCarry {
        QString fromRunner;  // "victory-nvidia": its folder, wherever the Runners page moved it
        QString fromFile;    // "victory-settings.txt", in that folder
        QString toFile;      // "darner-settings.txt", in this runner's folder
        QString oldPrefix;   // "VICTORY_"
        QString newPrefix;   // "DARNER_"
    };
    QList<SettingsCarry> carrySettings;
    // How it plays a game's mods (ModDeploy, docs/launcher-mods.md). No runner redirects the title's
    // file reads, so mods that replace game files work through a linked folder: the run is given a
    // folder of hard links to the game's files with the mods' files in their place, as the game's
    // folder ({gameDir}, {gameExe}, {gameExeDir}). Plugin mods (DLLs a runner loads into its process
    // before the title starts) are copied, by file name, into the folder the runner loads them from
    // and taken out after the run, any file they replaced put back.
    struct ModLoading {
        bool gameFiles = false;       // "gameFiles": "linkedFolder"
        QString pluginsInto;          // inside {runnerDir}/ or {installDir}/; empty: no plugin mods
        QStringList pluginExtensions; // lowercase, without the dot: {"dll", "asi"}
        QString note;                 // anything else to know, one line for Game details; empty: none
        bool loadsMods() const { return gameFiles || !pluginsInto.isEmpty(); }
    };
    ModLoading mods;
    QString windowReadyLine; // output line after which its game window may be touched; empty: when visible
    Stop stop = Stop::CloseWindow;
    int stopGraceMs = 5000;
    Embed embed = Embed::Docked;
    bool canPause = false;
    bool canOverlay = false;

    // A Core the launcher talks to: its own protocol (run, --control-pipe, --progress-json) and the
    // in-game view (docs/launcher-protocol.md).
    bool speaksCoreProtocol() const { return install == Install::BuiltIn; }
    // Nothing to install, pin, update, move or uninstall: the program is found through the emulator
    // path (AppSettings::emulatorPath).
    bool shipsWithLauncher() const { return install == Install::BuiltIn; }
    bool buildsFromArchive() const { return install == Install::BuildFromSource && commit.isEmpty(); }
    bool pinsConsole() const { return !consoleOnly.isEmpty(); }

    bool supportsPrecache() const { return speaksCoreProtocol() || !precache.isEmpty(); }
    // One sentence for the disabled control and the tooltip that say a pre-cache cannot be offered:
    // why this runner has none and what it does instead.
    QString precacheUnsupportedReason() const;
    // The tools this runner's build needs from the PC (Toolchains.h): its declared toolchains, plus
    // whatever its build steps run that needs a tool of its own (cargo -> rust, cmake, ninja, git,
    // msbuild/cl/link -> the Visual Studio C++ build tools). Empty: nothing is built.
    QStringList requiredTools() const;
    // Why the program cannot run on this PC as it stands (empty when it can): Windows 10 without the
    // Direct3D 12 runtime it needs beside it.
    QString runtimeProblem() const;
    // The curated version string: the release tag, or the first 7 characters of the commit.
    QString pinnedVersion() const;
    // True when the list pins something installable on this OS (a tag with asset and hash, or a commit).
    bool isPinned() const;
    // Whether it can run on this OS at all: always on Windows; on Linux unless linuxBuild says None.
    bool availableHere() const;
    // Why not, as a sentence, when it cannot: its Linux note, else that it runs on Windows only.
    QString notHereReason() const;
    // The spec as Linux uses it (the catalog applies it there): linuxBuild's pin in place of the Windows
    // one (mirrors then serve it from their forge's release, not an assetUrl of the Windows asset),
    // the setup steps it skips taken out, the recommendation's vendors its own, and
    // the Linux note (experimental or supported) put first in its disclaimer. Applying it twice changes nothing more.
    RunnerSpec forLinux() const;
    bool isBrokenVersion(const QString& version) const { return !version.isEmpty() && brokenVersions.contains(version, Qt::CaseInsensitive); }
    bool isSupersededVersion(const QString& version) const { return !version.isEmpty() && supersededVersions.contains(version, Qt::CaseInsensitive); }
    QString repoUrl() const;     // the repository's web page: https://github.com/<repo>, or <forge>/<repo>
    QString forgeName() const;   // who answers for the repository, for people: "GitHub", a named forge's name, or the forge's host
    QString downloadUrl() const; // the asset or source archive: assetUrl, else the forge's release download URL
    QString sourceLabel() const; // where it comes from, for people: placeLabel() of its repository, or of its archive
    QString cloneUrl() const;    // BuildFromSource from Git: repoUrl().git
    QStringList fetchUrls() const; // remotes, else {cloneUrl()}; then each mirror's clone URL not among them
    // The spec as each of its homes serves it, in the order they are tried: itself, then a copy per
    // mirror with that mirror's forge, repo and assetUrl in place (and no mirrors of its own).
    QList<RunnerSpec> homes() const;
    QStringList downloadUrls() const; // downloadUrl() of each home, without repeats
    // Who served this URL, for people: the sourceLabel() of the mirror it came from, else the runner's
    // own sourceLabel() (its repository, its assetUrl and its remotes).
    QString labelFor(const QString& url) const;
    // A place for people: "<host><path>", or for a forge people know by a name (the community mirror)
    // "<name>: <path>", so its host is shown only where the full address is (a tooltip).
    static QString placeLabel(const QUrl& url);
    // The text with every address and "<host>/<path>" label on a named forge put as placeLabel(): for
    // log lines, errors and install records that hold one (written by tools or by older launchers).
    static QString forPeople(const QString& text);
    QString dataDir() const;     // runners\<id>: install record, app\, and the runner's own data
    // runners\<id>\app (release) or runners\<id>\bin (built); an adopted install's own folder while it
    // runs from there (Paths::adoptedRunner), unless launcherCopy is set
    QString installDir() const;
    // What {runnerDir} names for the runner itself (its data\, cache\ and settings files): dataDir(),
    // or an adopted install's home, so it keeps the saves, settings and caches it had before.
    QString homeDir() const;
    // A catalog value with an adopted install's own shader cache put for {runnerDir}/cache.
    QString adoptedValue(const QString& value) const;
    QString checkoutDir() const; // runners\<id>\s: the source checkout (short: deep paths break some builds)
    QString targetDir() const;   // runners\<id>\t: CARGO_TARGET_DIR
    // Values for every token, for one game (gameExe may be empty for runner-wide commands).
    QList<QPair<QString, QString>> tokens(const QString& gameDir, const QString& gameExe, const QString& titleId,
                                          const QString& deviceType, quintptr hostHwnd) const;
    // The cache dir with its tokens filled in; empty when unknown.
    QString resolvedCacheDir() const;
    // The choice a game made among this runner's settings, or empty for the runner's own default.
    static QString settingValue(const Setting& setting, const QVariantMap& overrides);
    // What the game's choices add to its runs: environment entries. The pre-cache runs with the same
    // environment but keeps its own arguments.
    QList<QPair<QString, QString>> settingEnvironment(const QVariantMap& overrides) const;
    // A run's arguments: launchArgs, then each option's (arguments while on, offArguments while off;
    // choices from AppSettings::runnerOptions), then the game's settings', tokens filled in. A setting's
    // runnerArguments go in before the first "--" (what follows it is the game's), else at the end.
    QStringList runArguments(const QList<QPair<QString, QString>>& tokens, const QHash<QString, bool>& choices, const QVariantMap& overrides) const;
    // The system environment less clearEnvironment and less every variable an option or a setting sets,
    // plus the spec's and that of each option on (choices
    // from AppSettings::runnerOptions, else its default), plus the game's settings (AppSettings::
    // gameOverrides), tokens filled in; creates the *_DIR folders it names.
    QProcessEnvironment processEnvironment(const QList<QPair<QString, QString>>& tokens, const QHash<QString, bool>& choices,
                                           bool prepareDirectories = true, const QVariantMap& overrides = {}) const;
    static bool optionOn(const Option& option, const QHash<QString, bool>& choices) { return choices.value(option.key, option.on); }
    // Before every run and pre-cache: carries settings over (carrySettings), then writes configFile
    // atomically and makes the folders it names; returns why it could not (empty: done or nothing to do).
    QString writeConfig(const QList<QPair<QString, QString>>& tokens) const;
    // Before every run and pre-cache: when the version runner.json names is not the one written to
    // <runnerDir>/caches-version, empties each clearOnVersionChange folder and then writes it there;
    // returns why it could not (empty: done or nothing to do).
    QString clearCachesOfOtherVersions() const;
    // A clearOnVersionChange entry: {runnerDir} or {installDir}, then one or more names of letters,
    // digits, _ and - with inner dots, so no spelling (short name, stream, trailing dot, ".") reaches a
    // folder other than the one it reads as.
    static bool isPlainFolder(const QString& folder);
    // `text` with every line whose name starts with oldPrefix (after its indentation) renamed to newPrefix.
    static QString renamedSettings(const QString& text, const QString& oldPrefix, const QString& newPrefix);

    // Replace {token} in each argument with values[token]; unknown tokens stay as written.
    static QStringList expand(const QStringList& args, const QList<QPair<QString, QString>>& values);
    static QString expand(const QString& arg, const QList<QPair<QString, QString>>& values);
};

namespace Runners {

// The protocol Core (docs/launcher-protocol.md): in the list only while XSEMU_EMULATOR names its
// program, for development and the launcher's own tests. Players choose among runners only.
inline constexpr const char* kProtocolCore = "xsemu";
// The version an adopted install records when nothing identifies it as one the catalog lists.
inline constexpr const char* kCustomVersion = "custom";

// The runners of the catalog in use (RunnerCatalog.h), after the protocol Core when it is on. A newer
// catalog replaces the list; a pointer into an older one stays valid.
const QList<RunnerSpec>& curated();
const RunnerSpec* find(const QString& id);

// PCI vendor ids as DXGI and Linux report them.
inline constexpr quint32 kVendorNvidia = 0x10DE;
inline constexpr quint32 kVendorAmd = 0x1002;
inline constexpr quint32 kVendorIntel = 0x8086;
QString vendorName(quint32 vendorId); // "NVIDIA", "AMD", "Intel", "" when unknown

// The Windows build number the launcher runs on (22000 and up is Windows 11); 0 elsewhere.
// %XSEMU_WINDOWS_BUILD% stands in for it, for tests and the screenshot lever.
int windowsBuild();
bool onWindows10();
// Whether a GPU of this vendor and name runs mesh shaders and shader model 6.6, which the VIctory
// forks need: NVIDIA Turing and later (GTX 16xx, RTX 20xx and up), AMD RDNA 2 and later (RX 6000 and
// up), Intel Arc. Empty names and other vendors: no.
bool gpuRunsMeshShaders(quint32 vendorId, const QString& gpuName);

// The Windows build that first offers Direct3D 12 GPU upload heaps: Windows 11 24H2.
inline constexpr int kUploadHeapsBuild = 26100;
// Why Direct3D 12 GPU upload heaps (the title's memory in the card's memory over resizable BAR) cannot
// be had on this PC, as a sentence; empty when they can or may. What Direct3D 12 answered decides when
// it answered (`reported`); otherwise the Windows build must be 26100 or newer and the GPU a GeForce
// RTX 30 or newer: NVIDIA gives RTX 20 and GTX 16 cards (Turing) no resizable BAR, older ones are no
// RTX at all, and other vendors are not what a runner asking this is for.
QString gpuUploadHeapsProblem(int windowsBuild, quint32 vendorId, const QString& gpuName, GpuUploadHeaps reported);

// What the recommendation knows of this PC beyond its GPU and memory.
struct PcFeatures {
    int windowsBuild = Runners::windowsBuild();
    GpuUploadHeaps uploadHeaps = GpuUploadHeaps::Unknown;
    std::optional<bool> meshShaders = std::nullopt;
};

struct Recommendation {
    QString runnerId;
    QString reason;       // a human sentence: why this runner for this PC
    bool lowVram = false; // it was picked for the card's VRAM, not for its vendor
};

// The first curated runner recommended for this PC: one tuned for a GPU with this much VRAM when the
// card has little of it, else the first for this GPU's vendor (RunnerSpec::recommendFor) that the PC
// has the RAM for, whose GPU runs mesh shaders when it needs them, and that is installed or
// installable; otherwise none (runnerId empty), and the reason says what to do instead. installable(id) says whether
// a runner is installed already or pinned so it can be installed. The reason always says why.
template <typename Installable>
Recommendation recommend(quint32 gpuVendorId, const QString& gpuName, quint64 vramBytes, quint64 ramBytes, Installable installable, const PcFeatures& pc = {})
{
    const QString gpu = gpuName.isEmpty() ? QStringLiteral("this PC's GPU") : gpuName;
    const RunnerSpec::Vendor want = gpuVendorId == kVendorAmd      ? RunnerSpec::Vendor::Amd
                                    : gpuVendorId == kVendorNvidia ? RunnerSpec::Vendor::Nvidia
                                                                   : RunnerSpec::Vendor::Any;
    const bool meshShaders = pc.meshShaders ? *pc.meshShaders : gpuRunsMeshShaders(gpuVendorId, gpuName);
    // A card with little VRAM runs the title only on a fork tuned down to fit it, so that budget
    // decides first and the vendor does not: a 4 GB Radeon gets the 4 GB fork, not the full-size one.
    for (const RunnerSpec& r : curated()) {
        if (r.recommendMaxVramBytes == 0 || vramBytes == 0 || vramBytes > r.recommendMaxVramBytes
            || (r.recommendMinVramBytes != 0 && vramBytes < r.recommendMinVramBytes)
            || (r.recommendNeedsMeshShaders && !meshShaders)
            || (r.recommendFor != RunnerSpec::Vendor::Any && !r.recommendedFor(want))
            || ramBytes < r.recommendMinRamBytes || !installable(r.id))
            continue;
        const double gb = double(vramBytes) / (1024.0 * 1024.0 * 1024.0);
        return {r.id, QStringLiteral("Recommended for low-VRAM GPUs: %1 has %2 of VRAM, and %3.")
                            .arg(gpu, QStringLiteral("%1 GB").arg(QString::number(gb, 'g', 2)), r.recommendWhy),
                true};
    }
    if (want != RunnerSpec::Vendor::Any) {
        // a runner passed over because this PC cannot give it GPU upload heaps: said after the pick
        QString passedOver;
        for (const RunnerSpec& r : curated()) {
            if (!r.recommendedFor(want) || ramBytes < r.recommendMinRamBytes || !installable(r.id)
                || (r.recommendNeedsMeshShaders && !meshShaders))
                continue;
            if (r.recommendNeedsGpuUploadHeaps) {
                if (const QString problem = gpuUploadHeapsProblem(pc.windowsBuild, gpuVendorId, gpuName, pc.uploadHeaps); !problem.isEmpty()) {
                    if (passedOver.isEmpty())
                        passedOver = QStringLiteral(" %1 is not recommended here: %2 %3").arg(r.name, problem, r.disclaimer).trimmed();
                    continue;
                }
            }
            return {r.id, QStringLiteral("Recommended for %1: %2.%3").arg(gpu, r.recommendWhy, passedOver.isEmpty() ? QString() : QLatin1Char(' ') + passedOver)};
        }
        return {QString(), QStringLiteral("No runner for %1 GPUs can be installed on this PC yet. Pick one on the Runners page.%2")
                               .arg(vendorName(gpuVendorId), passedOver.isEmpty() ? QString() : QLatin1Char(' ') + passedOver)};
    }
    if (gpuVendorId == 0)
        return {QString(), QStringLiteral("The GPU could not be identified, so no runner is recommended. Pick one on the Runners page.")};
    return {QString(), QStringLiteral("The runners are tuned for AMD or NVIDIA GPUs, so none is recommended for %1. Pick one on the Runners page.").arg(gpu)};
}

}
