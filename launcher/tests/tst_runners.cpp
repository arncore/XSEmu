// Runners: the curated list, the recommendation, progress parsing, and real installs (a release
// asset over file:// with its SHA-256, and a source build from a local Git repository).
#include "AppSettings.h"
#include "DiskSpace.h"
#include "EmulatorController.h"
#include "Game.h"
#include "Paths.h"
#include "ProcessGate.h"
#include "ProgressParsers.h"
#include "Runner.h"
#include "RunnerCatalog.h"
#include "RunnerInstall.h"
#include "RunnerManager.h"
#include "RunnerUpdate.h"

#include <algorithm>

#include <QCryptographicHash>
#include <QDateTime>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QRegularExpression>
#include <QScopeGuard>
#include <QSignalSpy>
#include <QStandardPaths>
#include <QTcpServer>
#include <QTcpSocket>
#include <QTemporaryDir>
#include <QTest>
#include <QTimeZone>
#include <QUrl>
#include <QtEndian>

#include <tuple>

namespace {

constexpr quint64 kGb = 1024ULL * 1024 * 1024;

bool run(const QString& program, const QStringList& args, const QString& dir)
{
    QProcess p;
    p.setWorkingDirectory(dir);
    p.start(program, args);
    return p.waitForFinished(30000) && p.exitStatus() == QProcess::NormalExit && p.exitCode() == 0;
}

QString sha256(const QString& path)
{
    QFile f(path);
    QCryptographicHash h(QCryptographicHash::Sha256);
    f.open(QIODevice::ReadOnly);
    h.addData(&f);
    return QString::fromLatin1(h.result().toHex());
}

quint32 crc32(const QByteArray& bytes)
{
    quint32 crc = 0xFFFFFFFFu;
    for (const char c : bytes) {
        crc ^= static_cast<unsigned char>(c);
        for (int k = 0; k < 8; ++k)
            crc = (crc >> 1) ^ (0xEDB88320u & (0u - (crc & 1u)));
    }
    return ~crc;
}

// A stored zip as a Windows tool makes one: made on MS-DOS's file system, its paths as given (with
// backslashes between folders)
QByteArray windowsZip(const QList<QPair<QString, QByteArray>>& files)
{
    const auto u16 = [](quint16 v) { QByteArray b(2, '\0'); qToLittleEndian(v, b.data()); return b; };
    const auto u32 = [](quint32 v) { QByteArray b(4, '\0'); qToLittleEndian(v, b.data()); return b; };
    QByteArray body, directory;
    for (const auto& [path, bytes] : files) {
        const QByteArray name = path.toUtf8();
        const QByteArray common = u16(20) + u16(0) + u16(0) + u16(0) + u16(0x21) + u32(crc32(bytes)) + u32(quint32(bytes.size()))
            + u32(quint32(bytes.size())) + u16(quint16(name.size())) + u16(0);
        directory += u32(0x02014b50) + u16(20) + common + u16(0) + u16(0) + u16(0) + u32(0x20) + u32(quint32(body.size())) + name;
        body += u32(0x04034b50) + common + name + bytes;
    }
    const quint16 count = quint16(files.size());
    return body + directory + u32(0x06054b50) + u16(0) + u16(0) + u16(count) + u16(count) + u32(quint32(directory.size()))
        + u32(quint32(body.size())) + u16(0);
}

}

class TestRunners : public QObject {
    Q_OBJECT
private slots:
    void initTestCase();
    void curatedList();
    void precacheCapability();
    void larpLaunchesAsItsRelease();
    void larpAmdLaunchesAsItsRelease();
    void vodkaLaunchesAsItsAuthorsLauncher();
    void vodkaRdnaLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn();
    void jaxeLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn();
    void clancyLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn();
    void larpGimzzyLaunchesAsItsPackage();
    void victoryLite();
    void victoryRunnersDisableOwnPreload();
    void runnerRuntimeOnWindows10();
    void meshShaderFamilies();
    void reportedMeshShaderSupport();
    void darnerRunner();
    void aReplacedRunnerInstallsNoMore();
    void aWithdrawnRunnerInstallsNoMoreButKeepsPlaying();
    void aRunnerOnAForgeIsFetchedFromIt();
    void darnerNoLongerCarriesVictoryNvidiaSettings();
    void sandbarRunner();
    void optionAndSettingVariablesAreNeverInherited();
    void sandbarSettingsReachItsRuns();
    void darnerSettingsReachItsRuns();
    void sandbarUploadHeapDetection();
    void sandbarRecommendation();
    void sandbarInstallsFromItsZip();
    void defaultRunnerFallsBackToARunner();
    void recommendation();
    void parsers_data();
    void parsers();
    void installsReleaseAsset();
    void aReleaseFetchesItsFilesIntoThePackage();
    void unzipsBackslashWarningAloneIsNoFailure();
    void aZipMadeOnWindowsUnpacksIntoItsFolders();
    void installsStandaloneExecutable();
    void reinstallKeepsPlacedRuntime();
    void copyPlacedRuntimeCoversARebuildElsewhere();
    void ensurePlacedRuntimeRestoresFromRollbackCopy();
#ifdef Q_OS_LINUX
    void rejectsDownloadWriteFailure();
#endif
    void cancellingLeavesNoFailure();
    void aFailedDownloadIsRetried();
    void aDownloadFallsBackToEachMirrorAndRecordsWhoServedIt();
    void aRefusedDownloadIsNotRetriedButAFailingServerIs();
    void rejectsWrongHash();
    void buildsFromSource();
    void buildsFromSourceArchive();
    void refusesSourceArchiveWithWrongHash();
    void stepProgramsUseTheStepsPath();
    void locationPersistsAcrossRestarts();
    void moveKeepsTheInstall();
    void moveCopiesAcrossDrives();
    void rebuildThere();
    void closingDuringARebuildKeepsTheOldLocation();
    void closingAfterTheSettingsAreGoneHasNothingToRollBack();
    void refusesWhileBusy();
    void runnersFolderKeepsInstalledRunners();
    void freeSpaceWarning();
    void uninstallDeletesOffTheUiThread();
    void uninstallRefusedWhileInUse();
    void fetchFallsBackAndChecksIds();

private:
    void ensureBuilt(RunnerManager& m, const QString& id);
    void resetLocations();

    // a copy of a listed archive runner pointed at m_sourceZip, built with cmake -E copy
    RunnerSpec archiveRunner(const QString& id, const QString& sha256) const;

    QTemporaryDir m_dir;
    QString m_zip;
    QString m_sourceZip; // a source archive: README at its root, no top-level folder
    bool m_haveGit = false;
    QString m_commit;
    QString m_tree;
};

void TestRunners::initTestCase()
{
    qputenv("XSEMU_RUNNERS_DIR", m_dir.filePath(QStringLiteral("runners")).toUtf8());

    // a release asset: one top-level folder holding the program and a file the spec copies
    const QString pkg = m_dir.filePath(QStringLiteral("pkg/fake-1.0"));
    QVERIFY(QDir().mkpath(pkg + QStringLiteral("/native")));
    for (const QString& name : {QStringLiteral("native/engine"), QStringLiteral("runtime.dll")}) {
        QFile f(QDir(pkg).filePath(name));
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write(name.toUtf8());
    }
    m_zip = m_dir.filePath(QStringLiteral("fake-1.0.zip"));
#ifdef Q_OS_WIN
    QVERIFY(run(QStringLiteral("tar"), {QStringLiteral("-a"), QStringLiteral("-c"), QStringLiteral("-f"), m_zip, QStringLiteral("fake-1.0")}, m_dir.filePath(QStringLiteral("pkg"))));
#else
    if (!QStandardPaths::findExecutable(QStringLiteral("unzip")).isEmpty())
        QVERIFY(run(QStringLiteral("python3"), {QStringLiteral("-c"), QStringLiteral("import shutil,sys; shutil.make_archive(sys.argv[1][:-4], 'zip', sys.argv[2], 'fake-1.0')"), m_zip, m_dir.filePath(QStringLiteral("pkg"))}, m_dir.path()));
#endif

    // a source archive as a mirror publishes one: the tree's files at the top
    const QString archiveTree = m_dir.filePath(QStringLiteral("archive-src"));
    QVERIFY(QDir().mkpath(archiveTree));
    {
        QFile f(QDir(archiveTree).filePath(QStringLiteral("README")));
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write("runner source from an archive\n");
        f.flush();
        QVERIFY(f.setFileTime(QDateTime(QDate(2020, 1, 1), QTime(0, 0), QTimeZone::utc()), QFileDevice::FileModificationTime));
    }
    m_sourceZip = m_dir.filePath(QStringLiteral("archive-source.zip"));
#ifdef Q_OS_WIN
    QVERIFY(run(QStringLiteral("tar"), {QStringLiteral("-a"), QStringLiteral("-c"), QStringLiteral("-f"), m_sourceZip, QStringLiteral("README")}, archiveTree));
#else
    if (!QStandardPaths::findExecutable(QStringLiteral("unzip")).isEmpty())
        QVERIFY(run(QStringLiteral("python3"), {QStringLiteral("-c"), QStringLiteral("import shutil,sys; shutil.make_archive(sys.argv[1][:-4], 'zip', sys.argv[2])"), m_sourceZip, archiveTree}, m_dir.path()));
#endif

    // a source repository with one commit
    const QString repo = m_dir.filePath(QStringLiteral("repo"));
    m_haveGit = !QStandardPaths::findExecutable(QStringLiteral("git")).isEmpty();
    if (m_haveGit) {
        QDir().mkpath(repo);
        QFile f(QDir(repo).filePath(QStringLiteral("README")));
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write("runner source\n");
        f.close();
        const QStringList id = {QStringLiteral("-c"), QStringLiteral("user.name=t"), QStringLiteral("-c"), QStringLiteral("user.email=t@t")};
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("init"), QStringLiteral("-q")}, repo));
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("add"), QStringLiteral("README")}, repo));
        QVERIFY(run(QStringLiteral("git"), id + QStringList{QStringLiteral("commit"), QStringLiteral("-q"), QStringLiteral("-m"), QStringLiteral("one")}, repo));
        QProcess p;
        p.setWorkingDirectory(repo);
        p.start(QStringLiteral("git"), {QStringLiteral("rev-parse"), QStringLiteral("HEAD")});
        QVERIFY(p.waitForFinished());
        m_commit = QString::fromLatin1(p.readAllStandardOutput()).trimmed();
        // allow fetching an unadvertised commit by SHA from this repository
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("config"), QStringLiteral("uploadpack.allowReachableSHA1InWant"), QStringLiteral("true")}, repo));
        QProcess tree;
        tree.setWorkingDirectory(repo);
        tree.start(QStringLiteral("git"), {QStringLiteral("rev-parse"), QStringLiteral("HEAD^{tree}")});
        QVERIFY(tree.waitForFinished());
        m_tree = QString::fromLatin1(tree.readAllStandardOutput()).trimmed();

        // three sources for fixture-remotes: one gone, one a different commit (another fork's tip), one the pin
        const QString other = m_dir.filePath(QStringLiteral("other"));
        QDir().mkpath(other);
        QFile o(QDir(other).filePath(QStringLiteral("README")));
        QVERIFY(o.open(QIODevice::WriteOnly));
        o.write("a later fork\n");
        o.close();
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("-c"), QStringLiteral("init.defaultBranch=main"), QStringLiteral("init"), QStringLiteral("-q")}, other));
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("add"), QStringLiteral("README")}, other));
        QVERIFY(run(QStringLiteral("git"), id + QStringList{QStringLiteral("commit"), QStringLiteral("-q"), QStringLiteral("-m"), QStringLiteral("fork")}, other));
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("clone"), QStringLiteral("-q"), QStringLiteral("--bare"), other, m_dir.filePath(QStringLiteral("remote-fork.git"))}, m_dir.path()));
        QVERIFY(run(QStringLiteral("git"), {QStringLiteral("clone"), QStringLiteral("-q"), QStringLiteral("--bare"), repo, m_dir.filePath(QStringLiteral("remote-pin.git"))}, m_dir.path()));
    }

    // The install tests' own runners: copies of catalog entries under ids of their own, in a saved runner
    // list (the built-in one plus these) that the launcher reads at its start, re-pinned by the feed below.
    // Each drops what would make it a recommendation or tie it to another runner.
    qputenv("XSEMU_LAUNCHER_DATA", m_dir.filePath(QStringLiteral("launcher")).toUtf8());
    QJsonObject catalog = QJsonDocument::fromJson(RunnerCatalog::builtIn()).object();
    QJsonArray entries = catalog.value(QStringLiteral("runners")).toArray();
    const auto fixture = [&entries](const char* from, const char* id, const char* name) {
        QJsonObject o;
        for (const QJsonValue& v : entries) {
            if (v.toObject().value(QStringLiteral("id")).toString() == QLatin1String(from))
                o = v.toObject();
        }
        for (const QString& key : o.keys()) {
            if (key.startsWith(QLatin1String("recommend")) || key.startsWith(QLatin1String("runtime")) || key == QLatin1String("consoleOnly")
                || key == QLatin1String("carrySettings") || key == QLatin1String("brokenVersions"))
                o.remove(key);
        }
        o.insert(QStringLiteral("id"), QLatin1String(id));
        o.insert(QStringLiteral("name"), QLatin1String(name));
        return o;
    };
    QJsonArray checkThenStep; // a check step, then one cancelled by closing its input
    checkThenStep.append(QJsonObject{{QStringLiteral("label"), QStringLiteral("Checking the shaders")},
                                     {QStringLiteral("args"), QJsonArray{QStringLiteral("precompile-check"), QStringLiteral("{gameDir}")}},
                                     {QStringLiteral("parser"), QStringLiteral("kelvaroq")},
                                     {QStringLiteral("check"), true}});
    checkThenStep.append(QJsonObject{{QStringLiteral("args"), QJsonArray{QStringLiteral("precompile"), QStringLiteral("{gameDir}")}},
                                     {QStringLiteral("parser"), QStringLiteral("kelvaroq")},
                                     {QStringLiteral("cancel"), QStringLiteral("closeStdin")}});
    QJsonObject release = fixture("larp", "fixture-release", "Release fixture");
    release.insert(QStringLiteral("precache"), checkThenStep);
    QJsonArray warmStep; // a step that runs only once an earlier run left the file it reads
    warmStep.append(QJsonObject{{QStringLiteral("args"), QJsonArray{QStringLiteral("warm"), QStringLiteral("--used")}},
                                {QStringLiteral("parser"), QStringLiteral("victory-warm")},
                                {QStringLiteral("needs"), QJsonArray{QStringLiteral("{cacheDir}/pipelines/known-pipelines.bin")}}});
    QJsonObject source = fixture("victory-lite", "fixture-source", "Source fixture");
    source.insert(QStringLiteral("precache"), warmStep);
    // a source archive with no Git home: built from a download pinned by its SHA-256
    const auto archive = [&fixture](const char* id, const char* name) {
        QJsonObject o = fixture("victory-lite", id, name);
        for (const char* key : {"repo", "commit", "tree", "remotes", "mirrors", "toolchains"})
            o.remove(QLatin1String(key));
        o.insert(QStringLiteral("releaseTag"), QStringLiteral("v1.0"));
        o.insert(QStringLiteral("assetName"), QStringLiteral("archive-source.zip"));
        o.insert(QStringLiteral("assetUrl"), QStringLiteral("https://example.org/{tag}/archive-source.zip"));
        o.insert(QStringLiteral("assetSha256"), QString(64, QLatin1Char('c')));
        return o;
    };
    QJsonObject replaced = fixture("sandbar", "fixture-replaced", "Replaced fixture");
    replaced.insert(QStringLiteral("replacedBy"), QStringLiteral("darner"));
    for (const QJsonObject& o : {release, fixture("larp", "fixture-wrong-hash", "Wrong hash fixture"), source,
                                 fixture("victory-lite", "fixture-remotes", "Remotes fixture"), archive("fixture-archive", "Archive fixture"),
                                 archive("fixture-archive-wrong-hash", "Archive wrong hash fixture"), replaced})
        entries.append(o);
    catalog.insert(QStringLiteral("runners"), entries);
    QVERIFY(RunnerCatalog::save(QJsonDocument(catalog).toJson()));

    // re-pin the fixtures at the local asset and repositories before the list is first read
    // (append, not QJsonArray{QJsonArray{...}}: MSVC takes that as a copy of the inner array)
    QJsonArray buildSteps;
    buildSteps.append(QJsonArray{QStringLiteral("git"), QStringLiteral("archive"), QStringLiteral("-o"), QStringLiteral("{targetDir}/runner.tar"), QStringLiteral("HEAD")});
    QJsonObject feed;
    feed.insert(QStringLiteral("fixture-release"), QJsonObject{{QStringLiteral("tag"), QStringLiteral("v1.0")},
                                                                {QStringLiteral("asset"), QStringLiteral("fake-1.0.zip")},
                                                                {QStringLiteral("sha256"), QFileInfo::exists(m_zip) ? sha256(m_zip) : QString(64, QLatin1Char('0'))},
                                                                {QStringLiteral("url"), QUrl::fromLocalFile(m_zip).toString()},
                                                                {QStringLiteral("executable"), QStringLiteral("native/engine")}});
    feed.insert(QStringLiteral("fixture-wrong-hash"), QJsonObject{{QStringLiteral("tag"), QStringLiteral("v1.0")},
                                                                   {QStringLiteral("asset"), QStringLiteral("fake-1.0.zip")},
                                                                   {QStringLiteral("sha256"), QString(64, QLatin1Char('a'))},
                                                                   {QStringLiteral("url"), QUrl::fromLocalFile(m_zip).toString()},
                                                                   {QStringLiteral("executable"), QStringLiteral("native/engine")}});
    for (const char* id : {"larp", "larp-amd", "larp-gimzzy", "larp-community", "larp-community-amd", "sandbar", "darner", "victory-lite", "fixture-archive", "fixture-archive-wrong-hash", "fixture-replaced"})
        feed.insert(QLatin1String(id), QJsonObject{{QStringLiteral("keep"), true}});
    feed.insert(QStringLiteral("fixture-source"), QJsonObject{{QStringLiteral("commit"), m_commit.isEmpty() ? QString(40, QLatin1Char('0')) : m_commit},
                                                               {QStringLiteral("repo"), QUrl::fromLocalFile(repo).toString()},
                                                               {QStringLiteral("buildSteps"), buildSteps},
                                                               {QStringLiteral("artifacts"), QJsonObject{{QStringLiteral("runner.tar"), QStringLiteral("runner.tar")}}},
                                                               {QStringLiteral("executable"), QStringLiteral("runner.tar")}});
    feed.insert(QStringLiteral("fixture-remotes"), QJsonObject{{QStringLiteral("commit"), m_commit.isEmpty() ? QString(40, QLatin1Char('0')) : m_commit},
                                                                {QStringLiteral("tree"), m_tree},
                                                                {QStringLiteral("remotes"), QJsonArray{QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("remote-gone.git"))).toString(),
                                                                                                       QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("remote-fork.git"))).toString(),
                                                                                                       QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("remote-pin.git"))).toString()}},
                                                                {QStringLiteral("buildSteps"), buildSteps},
                                                                {QStringLiteral("artifacts"), QJsonObject{{QStringLiteral("runner.tar"), QStringLiteral("runner.tar")}}},
                                                                {QStringLiteral("executable"), QStringLiteral("runner.tar")}});
    const QString feedPath = m_dir.filePath(QStringLiteral("feed.json"));
    QFile f(feedPath);
    QVERIFY(f.open(QIODevice::WriteOnly));
    f.write(QJsonDocument(feed).toJson());
    f.close();
    qputenv("XSEMU_RUNNER_FEED", feedPath.toUtf8());
}

// A repository on a Gitea or Forgejo forge: its page, clone URL and release downloads are on that
// forge, at the paths GitHub uses; with no forge they are GitHub's.
void TestRunners::aRunnerOnAForgeIsFetchedFromIt()
{
    RunnerSpec r;
    r.repo = QStringLiteral("github/owner--fork");
    r.forge = QStringLiteral("https://forge.example.org/");
    r.install = RunnerSpec::Install::ReleaseAsset;
    r.releaseTag = QStringLiteral("v1.2");
    r.assetName = QStringLiteral("fork-1.2-win64.zip");
    QCOMPARE(r.repoUrl(), QStringLiteral("https://forge.example.org/github/owner--fork"));
    QCOMPARE(r.forgeName(), QStringLiteral("forge.example.org"));
    QCOMPARE(r.sourceLabel(), QStringLiteral("forge.example.org/github/owner--fork"));
    QCOMPARE(r.cloneUrl(), QStringLiteral("https://forge.example.org/github/owner--fork.git"));
    QCOMPARE(r.fetchUrls(), QStringList{r.cloneUrl()});
    QCOMPARE(r.downloadUrl(), QStringLiteral("https://forge.example.org/github/owner--fork/releases/download/v1.2/fork-1.2-win64.zip"));

    r.forge.clear();
    r.repo = QStringLiteral("owner/fork");
    QCOMPARE(r.forgeName(), QStringLiteral("GitHub"));
    QCOMPARE(r.sourceLabel(), QStringLiteral("github.com/owner/fork"));
    QCOMPARE(r.cloneUrl(), QStringLiteral("https://github.com/owner/fork.git"));
    QCOMPARE(r.downloadUrl(), QStringLiteral("https://github.com/owner/fork/releases/download/v1.2/fork-1.2-win64.zip"));
}

void TestRunners::curatedList()
{
    // the catalog's runners, in its order, then the install tests' fixtures from the saved list
    const QStringList catalogIds{QStringLiteral("larp"), QStringLiteral("larp-gimzzy"), QStringLiteral("larp-community"), QStringLiteral("larp-community-amd"),
                                 QStringLiteral("larp-amd"), QStringLiteral("clancy"), QStringLiteral("vodka"), QStringLiteral("vodka-rdna"), QStringLiteral("jaxe"),
                                 QStringLiteral("sandbar"), QStringLiteral("darner"), QStringLiteral("victory-lite")};
    const QStringList fixtureIds{QStringLiteral("fixture-release"), QStringLiteral("fixture-wrong-hash"), QStringLiteral("fixture-source"),
                                 QStringLiteral("fixture-remotes"), QStringLiteral("fixture-archive"), QStringLiteral("fixture-archive-wrong-hash"),
                                 QStringLiteral("fixture-replaced")};
    const RunnerCatalog builtIn = RunnerCatalog::parse(RunnerCatalog::builtIn());
    QVERIFY2(builtIn.usable() && builtIn.skipped.isEmpty(), qPrintable(builtIn.error + builtIn.skipped.join(QLatin1Char(' '))));
    QStringList builtInIds;
    for (const RunnerSpec& r : builtIn.runners)
        builtInIds << r.id;
    QCOMPARE(builtInIds, catalogIds);
    const QList<RunnerSpec>& list = Runners::curated();
    QStringList ids;
    for (const RunnerSpec& r : list)
        ids << r.id;
    QCOMPARE(ids, catalogIds + fixtureIds);
    // runners only: no Core ships with the launcher, and the protocol Core is in the list only while
    // XSEMU_EMULATOR names a program (this test sets none)
    QVERIFY(!Runners::find(QStringLiteral("xsemu")));
    QVERIFY(!Runners::find(QStringLiteral("xsemu-core")));
    for (const RunnerSpec& r : list) {
        QVERIFY2(!r.shipsWithLauncher() && !r.speaksCoreProtocol(), qPrintable(r.id));
        QVERIFY2(Runners::find(r.id) == &r, qPrintable(r.id));
        QVERIFY2(r.isPinned() || r.shipsWithLauncher(), qPrintable(r.id)); // the feed re-pins the Windows-only ones here
        if (!r.speaksCoreProtocol()) {
            QVERIFY(!r.canPause && !r.canOverlay);
            QCOMPARE(r.embed, RunnerSpec::Embed::Docked);
        }
    }
    // one runner takes one console: VIctory-LITE's own 4 GB launcher always starts a Series S, so games
    // that use it run as that console
    for (const RunnerSpec& r : list) {
        if (r.id == QLatin1String("victory-lite"))
            QCOMPARE(r.consoleOnly, QStringLiteral("lockhart"));
        else
            QVERIFY2(r.consoleOnly.isEmpty(), qPrintable(r.id));
    }
    QVERIFY(Runners::find(QStringLiteral("victory-lite"))->pinsConsole());
    QVERIFY(!Runners::find(QStringLiteral("larp"))->pinsConsole());

    // a pre-cache as the list declares it: a check step first, then one stopped by closing its input
    const RunnerSpec* k = Runners::find(QStringLiteral("fixture-release"));
    QVERIFY(k);
    QCOMPARE(k->precache.size(), 2);
    QVERIFY(k->precache.first().check);
    QCOMPARE(k->precache.first().cancel, RunnerSpec::PrecacheCancel::Kill);
    QCOMPARE(k->precache.first().label, QStringLiteral("Checking the shaders"));
    QVERIFY(!k->precache.last().check);
    QCOMPARE(k->precache.last().cancel, RunnerSpec::PrecacheCancel::CloseStdin);
    QCOMPARE(k->stop, RunnerSpec::Stop::SysCommandClose);
    QVERIFY(!k->note.isEmpty());

    const auto tokens = k->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    QCOMPARE(RunnerSpec::expand(k->precache.first().args, tokens), (QStringList{QStringLiteral("precompile-check"), QDir::toNativeSeparators(QStringLiteral("/g"))}));
    QCOMPARE(QDir::fromNativeSeparators(k->resolvedCacheDir()), QDir(Paths::runnerDir(QStringLiteral("fixture-release"))).filePath(QStringLiteral("cache")));
    QCOMPARE(RunnerSpec::expand(QStringLiteral("{console} {unknown}"), k->tokens({}, {}, {}, QStringLiteral("anaconda"), 0)), QStringLiteral("series-x {unknown}"));
    QCOMPARE(RunnerSpec::expand(QStringLiteral("{console}"), tokens), QStringLiteral("series-s"));

    // a step that needs what an earlier run left
    const RunnerSpec* f = Runners::find(QStringLiteral("fixture-source"));
    QVERIFY(f);
    QCOMPARE(f->precache.size(), 1);
    QCOMPARE(RunnerSpec::expand(f->precache.last().args, tokens), (QStringList{QStringLiteral("warm"), QStringLiteral("--used")}));
    QCOMPARE(f->precache.last().needs, QStringList{QStringLiteral("{cacheDir}/pipelines/known-pipelines.bin")});
}

// The pre-cache is a declared capability, not a name: a spec with no steps has none, and everything
// that offers or refuses a pre-cache reads these two answers rather than the runner's id.
void TestRunners::precacheCapability()
{
    const RunnerSpec* k = Runners::find(QStringLiteral("darner"));
    QVERIFY(k);
    QVERIFY(k->supportsPrecache());
    QVERIFY(k->precacheUnsupportedReason().contains(QStringLiteral("no shader pre-cache")));

    RunnerSpec port; // a port that builds its shaders while the game runs, as the list would declare it
    port.install = RunnerSpec::Install::ReleaseAsset;
    port.id = QStringLiteral("example-port");
    port.name = QStringLiteral("Example Port");
    QVERIFY(port.precache.isEmpty());
    QVERIFY(!port.supportsPrecache());
    QCOMPARE(port.precacheUnsupportedReason(),
             QStringLiteral("Example Port has no shader pre-cache; it builds what it needs while the game runs."));
}

// larp starts the way its author's release does (its launch.ps1): only its own LARP_* variables, a
// Series S named, the stream budget before "--" (a switch listed ahead of Skip intro videos, so every
// launcher puts it there), and the title's own -skipToIIS after it, last. Mouse and keyboard read the
// package's bindings.ini, an output size is passed only when one is chosen, and the add-ons the
// script would call owned (LARP_OWNED) never reach it, even from the launcher's own environment.
void TestRunners::larpLaunchesAsItsRelease()
{
    const RunnerSpec* l = Runners::find(QStringLiteral("larp"));
    QVERIFY(l);
    QCOMPARE(l->executable, QStringLiteral("bin/larp.exe")); // the release package as its author ships it
    QCOMPARE(l->recommendFor, RunnerSpec::Vendor::Nvidia);
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = l->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = l->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(l->runArguments(lockhart, {{QStringLiteral("streamBudget"), true}}, {}),
             (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--stream-budget"), QStringLiteral("2000"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(l->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}}, {}), (start + QStringList{QStringLiteral("series-x")}));

    qputenv("LARP_SHADER_REPLACE", "C:/elsewhere");
    qputenv("LARP_FRAME_RATE", "30");
    qputenv("LARP_OWNED", "9PN4LLBR8RCH");
    qputenv("LARP_RESOLUTION", "3840x2160");
    const QProcessEnvironment defaults = l->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = l->processEnvironment(lockhart, {{QStringLiteral("keyboard"), false}}, false,
                                                             {{QStringLiteral("frameRate"), QStringLiteral("30")}, {QStringLiteral("resolution"), QStringLiteral("2560x1440")}});
    qunsetenv("LARP_SHADER_REPLACE");
    qunsetenv("LARP_FRAME_RATE");
    qunsetenv("LARP_OWNED");
    qunsetenv("LARP_RESOLUTION");
    auto larpNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("LARP_")))
                names << name;
        names.sort();
        return names;
    };
    QCOMPARE(larpNames(defaults), (QStringList{QStringLiteral("LARP_CACHE_DIR"), QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_PATH"), QStringLiteral("LARP_FRAME_RATE"),
                                               QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_MNK_BINDINGS")}));
    QCOMPARE(defaults.value(QStringLiteral("LARP_FRAME_RATE")), QStringLiteral("60"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_MNK_BINDINGS")).replace(QLatin1Char('\\'), QLatin1Char('/')),
             QDir(l->installDir()).filePath(QStringLiteral("bindings.ini")).replace(QLatin1Char('\\'), QLatin1Char('/')));
    QCOMPARE(larpNames(chosen), (QStringList{QStringLiteral("LARP_CACHE_DIR"), QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_PATH"), QStringLiteral("LARP_FRAME_RATE"),
                                             QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_RESOLUTION")}));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FRAME_RATE")), QStringLiteral("30"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_RESOLUTION")), QStringLiteral("2560x1440"));
    QVERIFY(l->clearEnvironment.contains(QStringLiteral("LARP_OWNED")));
}

// VODKA starts the way its author's launcher does (launcher/src-tauri/src/process/environment.rs): only its
// own LARP_* variables, the fetched runtimes' folders named (XeSS's too), the budgets before "--" and
// -skipToIIS after it by default. LARP_OWNED, which that launcher sets from two add-on switches of its own,
// never reaches it.
void TestRunners::vodkaLaunchesAsItsAuthorsLauncher()
{
    const RunnerSpec* v = Runners::find(QStringLiteral("vodka"));
    QVERIFY(v);
    QCOMPARE(v->executable, QStringLiteral("vodka.exe"));
    QCOMPARE(v->recommendFor, RunnerSpec::Vendor::Any);
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = v->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = v->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(v->runArguments(lockhart, {}, {}), (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(v->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}},
                             {{QStringLiteral("streamBudget"), QStringLiteral("2500")}, {QStringLiteral("cardBudget"), QStringLiteral("8192")}}),
             (start + QStringList{QStringLiteral("series-x"), QStringLiteral("--stream-budget"), QStringLiteral("2500"), QStringLiteral("--card-budget"), QStringLiteral("8192")}));

    qputenv("LARP_OWNED", "9PN4LLBR8RCH");
    qputenv("LARP_RT", "off");
    qputenv("LARP_MFG_UNLOCKER", "C:/elsewhere/MFGUnlocker.dll");
    const QProcessEnvironment defaults = v->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = v->processEnvironment(lockhart, {{QStringLiteral("mfgUnlocker"), true}}, false,
                                                             {{QStringLiteral("dlssInt8"), QStringLiteral("auto-precision")}});
    qunsetenv("LARP_OWNED");
    qunsetenv("LARP_RT");
    qunsetenv("LARP_MFG_UNLOCKER");
    auto larpNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("LARP_")))
                names << name;
        names.sort();
        return names;
    };
    const QStringList always{QStringLiteral("LARP_CACHE_DIR"),      QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_INT8_DIR"),
                             QStringLiteral("LARP_DLSS_PATH"),      QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_MNK_BINDINGS"),
                             QStringLiteral("LARP_STREAMLINE_DIR"), QStringLiteral("LARP_XESS_PATH")};
    QCOMPARE(larpNames(defaults), always);
    const auto inInstall = [v](const QString& path) { return QDir::toNativeSeparators(QDir(v->installDir()).filePath(path)); };
    const auto native = [](QString value) { return QDir::toNativeSeparators(value.replace(QLatin1Char('\\'), QLatin1Char('/'))); };
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_DLSS_PATH"))), inInstall(QStringLiteral("dlss")));
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_STREAMLINE_DIR"))), inInstall(QStringLiteral("streamline")));
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_XESS_PATH"))), inInstall(QStringLiteral("xess")));
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_MNK_BINDINGS"))), QDir::toNativeSeparators(QDir(v->homeDir()).filePath(QStringLiteral("bindings.ini"))));
    QStringList withChoices = always + QStringList{QStringLiteral("LARP_DLSS_INT8"), QStringLiteral("LARP_MFG_UNLOCKER")};
    withChoices.sort();
    QCOMPARE(larpNames(chosen), withChoices);
    QCOMPARE(native(chosen.value(QStringLiteral("LARP_MFG_UNLOCKER"))), inInstall(QStringLiteral("mfg/MFGUnlocker.dll")));
    QCOMPARE(chosen.value(QStringLiteral("LARP_DLSS_INT8")), QStringLiteral("auto-precision"));
    QVERIFY(v->clearEnvironment.contains(QStringLiteral("LARP_OWNED")));
}

// vodka-rdna starts the way its author's launcher does (VODKA's launcher/src-tauri/src/process.rs at its tag):
// only its own LARP_* variables, the fetched runtimes' folders named (XeSS's too), the budgets before "--" and
// -skipToIIS after it with LARP_SKIP_INTRO by default. LARP_OWNED, which that launcher sets from two add-on
// switches of its own, never reaches it, even when the launcher's own environment holds it.
void TestRunners::vodkaRdnaLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn()
{
    const RunnerSpec* v = Runners::find(QStringLiteral("vodka-rdna"));
    QVERIFY(v);
    QCOMPARE(v->executable, QStringLiteral("vodka.exe"));
    QCOMPARE(v->recommendFor, RunnerSpec::Vendor::Any);
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = v->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = v->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(v->runArguments(lockhart, {}, {}), (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(v->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}},
                             {{QStringLiteral("streamBudget"), QStringLiteral("2500")}, {QStringLiteral("cardBudget"), QStringLiteral("8192")}}),
             (start + QStringList{QStringLiteral("series-x"), QStringLiteral("--stream-budget"), QStringLiteral("2500"), QStringLiteral("--card-budget"), QStringLiteral("8192")}));

    qputenv("LARP_OWNED", "9PN4LLBR8RCH");
    qputenv("LARP_SHADER_REPLACE", "C:/elsewhere/shader-replace");
    qputenv("LARP_BVH_FENCES", "0");
    const QProcessEnvironment defaults = v->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = v->processEnvironment(lockhart, {{QStringLiteral("skipIntro"), false}, {QStringLiteral("weatherFix"), true}}, false,
                                                             {{QStringLiteral("antiLag"), QStringLiteral("on")}, {QStringLiteral("frameRate"), QStringLiteral("60")}});
    qunsetenv("LARP_OWNED");
    qunsetenv("LARP_SHADER_REPLACE");
    qunsetenv("LARP_BVH_FENCES");
    auto larpNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("LARP_")))
                names << name;
        names.sort();
        return names;
    };
    const QStringList always{QStringLiteral("LARP_CACHE_DIR"),      QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_INT8_DIR"),
                             QStringLiteral("LARP_DLSS_PATH"),      QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_MNK_BINDINGS"),
                             QStringLiteral("LARP_STREAMLINE_DIR"), QStringLiteral("LARP_XESS_PATH")};
    QStringList withIntroSkipped = always + QStringList{QStringLiteral("LARP_SKIP_INTRO")};
    withIntroSkipped.sort();
    QCOMPARE(larpNames(defaults), withIntroSkipped);
    QCOMPARE(defaults.value(QStringLiteral("LARP_SKIP_INTRO")), QStringLiteral("1"));
    const auto inInstall = [v](const QString& path) { return QDir::toNativeSeparators(QDir(v->installDir()).filePath(path)); };
    const auto native = [](QString value) { return QDir::toNativeSeparators(value.replace(QLatin1Char('\\'), QLatin1Char('/'))); };
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_FSR_PATH"))), inInstall(QStringLiteral("fsr")));
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_XESS_PATH"))), inInstall(QStringLiteral("xess")));
    QCOMPARE(native(defaults.value(QStringLiteral("LARP_DATA_DIR"))), QDir::toNativeSeparators(QDir(v->homeDir()).filePath(QStringLiteral("data"))));
    QStringList withChoices = always + QStringList{QStringLiteral("LARP_ANTI_LAG"), QStringLiteral("LARP_FRAME_RATE"), QStringLiteral("LARP_WEATHER_FIX")};
    withChoices.sort();
    QCOMPARE(larpNames(chosen), withChoices);
    QCOMPARE(chosen.value(QStringLiteral("LARP_ANTI_LAG")), QStringLiteral("on"));
    for (const char* name : {"LARP_OWNED", "LARP_SHADER_REPLACE", "LARP_BVH_FENCES"})
        QVERIFY2(v->clearEnvironment.contains(QString::fromLatin1(name)), name);
    for (const RunnerSpec::Option& o : v->options) {
        for (const auto& [name, value] : o.environment)
            QVERIFY2(!name.contains(QLatin1String("OWNED")), qPrintable(o.key));
    }
    for (const RunnerSpec::Setting& s : v->settings)
        QVERIFY2(!s.variable.contains(QLatin1String("OWNED")), qPrintable(s.key));
}

// jaxe starts the way its author's jaxe.ps1 does (Start-Game, Get-Launch): only its own JAXE_* variables,
// the shader, thread-priority, memory and present options that launcher passes on every card, Anti-Lag 2 and
// 16x texture filtering on, the
// budgets before "--" and -skipToIIS after it by default. Its store claims two paid add-ons unless JAXE_OWNED_ADDONS=0, which that launcher leaves
// unset by default: here it is always 0, even when the launcher's own environment says otherwise.
void TestRunners::jaxeLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn()
{
    const RunnerSpec* j = Runners::find(QStringLiteral("jaxe"));
    QVERIFY(j);
    QCOMPARE(j->executable, QStringLiteral("bin/jaxe.exe"));
    QCOMPARE(j->recommendFor, RunnerSpec::Vendor::Any);
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = j->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = j->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(j->runArguments(lockhart, {}, {}), (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(j->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}},
                             {{QStringLiteral("streamBudget"), QStringLiteral("3600")}, {QStringLiteral("cardBudget"), QStringLiteral("8192")}}),
             (start + QStringList{QStringLiteral("series-x"), QStringLiteral("--stream-budget"), QStringLiteral("3600"), QStringLiteral("--card-budget"), QStringLiteral("8192")}));

    qputenv("JAXE_OWNED_ADDONS", "1");
    qputenv("JAXE_ULTRAWIDE_DLL", "C:/elsewhere/dxgi.dll");
    qputenv("JAXE_COOP", "1");
    const QProcessEnvironment defaults = j->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = j->processEnvironment(lockhart, {{QStringLiteral("smoothCompile"), false}, {QStringLiteral("fsrFrameGeneration"), true}}, false,
                                                             {{QStringLiteral("upscaler"), QStringLiteral("xess")}});
    qunsetenv("JAXE_OWNED_ADDONS");
    qunsetenv("JAXE_ULTRAWIDE_DLL");
    qunsetenv("JAXE_COOP");
    auto jaxeNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("JAXE_")))
                names << name;
        names.sort();
        return names;
    };
    const QStringList always{QStringLiteral("JAXE_CACHE_DIR"),    QStringLiteral("JAXE_DATA_DIR"),     QStringLiteral("JAXE_DLSS_PATH"),
                             QStringLiteral("JAXE_FEED_DIRECT"),  QStringLiteral("JAXE_FSR_PATH"),     QStringLiteral("JAXE_MEMORY_ORPHANS"),
                             QStringLiteral("JAXE_OWNED_ADDONS"), QStringLiteral("JAXE_PRESENT_CAP"),  QStringLiteral("JAXE_SHADER_OPT"),
                             QStringLiteral("JAXE_TITLE_PRIO_CLAMP"), QStringLiteral("JAXE_XESS_PATH")};
    QStringList withDefaults = always + QStringList{QStringLiteral("JAXE_ANISOTROPY"), QStringLiteral("JAXE_ANISOTROPY_ALL"), QStringLiteral("JAXE_ANTILAG2"),
                                                    QStringLiteral("JAXE_PIPELINE_SMOOTH")};
    withDefaults.sort();
    QCOMPARE(jaxeNames(defaults), withDefaults);
    QCOMPARE(defaults.value(QStringLiteral("JAXE_OWNED_ADDONS")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("JAXE_OWNED_ADDONS")), QStringLiteral("0"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_SHADER_OPT")), QStringLiteral("200959"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_TITLE_PRIO_CLAMP")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_MEMORY_ORPHANS")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_ANTILAG2")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_PRESENT_CAP")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_ANISOTROPY")), QStringLiteral("16"));
    QCOMPARE(defaults.value(QStringLiteral("JAXE_ANISOTROPY_ALL")), QStringLiteral("1"));
    const auto inInstall = [j](const QString& path) { return QDir::toNativeSeparators(QDir(j->installDir()).filePath(path)); };
    const auto native = [](QString value) { return QDir::toNativeSeparators(value.replace(QLatin1Char('\\'), QLatin1Char('/'))); };
    QCOMPARE(native(defaults.value(QStringLiteral("JAXE_XESS_PATH"))), inInstall(QStringLiteral("bin/xess")));
    QCOMPARE(native(defaults.value(QStringLiteral("JAXE_DATA_DIR"))), QDir::toNativeSeparators(QDir(j->homeDir()).filePath(QStringLiteral("data"))));
    QStringList withChoices = always + QStringList{QStringLiteral("JAXE_ANISOTROPY"), QStringLiteral("JAXE_ANISOTROPY_ALL"), QStringLiteral("JAXE_ANTILAG2"),
                                                   QStringLiteral("JAXE_EVEN_PACING"), QStringLiteral("JAXE_FRAME_GENERATION"),
                                                   QStringLiteral("JAXE_FRAME_GENERATOR"), QStringLiteral("JAXE_UPSCALER")};
    withChoices.sort();
    QCOMPARE(jaxeNames(chosen), withChoices);
    QCOMPARE(chosen.value(QStringLiteral("JAXE_FRAME_GENERATOR")), QStringLiteral("fsr"));
    QCOMPARE(chosen.value(QStringLiteral("JAXE_UPSCALER")), QStringLiteral("xess"));
    for (const RunnerSpec::Option& o : j->options) {
        for (const auto& [name, value] : o.environment)
            QVERIFY2(name != QLatin1String("JAXE_OWNED_ADDONS"), qPrintable(o.key));
    }
    for (const RunnerSpec::Setting& s : j->settings)
        QVERIFY2(s.variable != QLatin1String("JAXE_OWNED_ADDONS"), qPrintable(s.key));
}

// Clancy starts the way its author's launcher does (apps/clancy-launcher/src/play.rs at its tag): only its own
// CLANCY_* variables, the fetched runtimes' folders named, the priority switches on by default and the stream
// budget after the console. CLANCY_OWNED, which that launcher sets from add-on switches of its own and which its
// store reads as owned add-ons, never reaches it, even when the launcher's own environment holds it.
void TestRunners::clancyLaunchesAsItsAuthorsLauncherAndClaimsNoAddOn()
{
    const RunnerSpec* c = Runners::find(QStringLiteral("clancy"));
    QVERIFY(c);
    QCOMPARE(c->executable, QStringLiteral("bin/clancy.exe"));
    QCOMPARE(c->recommendFor, RunnerSpec::Vendor::Any);
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = c->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = c->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(c->runArguments(lockhart, {}, {}), (start + QStringList{QStringLiteral("series-s")}));
    QCOMPARE(c->runArguments(anaconda, {}, {{QStringLiteral("streamBudget"), QStringLiteral("2500")}}),
             (start + QStringList{QStringLiteral("series-x"), QStringLiteral("--stream-budget"), QStringLiteral("2500")}));

    qputenv("CLANCY_OWNED", "9PN4LLBR8RCH");
    qputenv("CLANCY_SHADER_REPLACE", "C:/elsewhere/shader-replace");
    const QProcessEnvironment defaults = c->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = c->processEnvironment(lockhart, {{QStringLiteral("sdlPads"), true}, {QStringLiteral("priority"), false}}, false,
                                                             {{QStringLiteral("opacityMicromaps"), QStringLiteral("0")}});
    qunsetenv("CLANCY_OWNED");
    qunsetenv("CLANCY_SHADER_REPLACE");
    auto clancyNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("CLANCY_")))
                names << name;
        names.sort();
        return names;
    };
    const QStringList always{QStringLiteral("CLANCY_CACHE_DIR"), QStringLiteral("CLANCY_DATA_DIR"), QStringLiteral("CLANCY_DLSS_PATH"), QStringLiteral("CLANCY_FSR_PATH"),
                             QStringLiteral("CLANCY_XESS_PATH")};
    QStringList byDefault = always + QStringList{QStringLiteral("CLANCY_DISPLAY_SIZE"), QStringLiteral("CLANCY_MMCSS"), QStringLiteral("CLANCY_PRIORITY")};
    byDefault.sort();
    QCOMPARE(clancyNames(defaults), byDefault);
    QCOMPARE(defaults.value(QStringLiteral("CLANCY_PRIORITY")), QStringLiteral("above_normal"));
    QStringList withChoices = always + QStringList{QStringLiteral("CLANCY_DISPLAY_SIZE"), QStringLiteral("CLANCY_MMCSS"), QStringLiteral("CLANCY_RT_OMM"),
                                                   QStringLiteral("CLANCY_SDL_PATH")};
    withChoices.sort();
    QCOMPARE(clancyNames(chosen), withChoices);
    QCOMPARE(chosen.value(QStringLiteral("CLANCY_RT_OMM")), QStringLiteral("0"));
    const auto inInstall = [c](const QString& path) { return QDir::toNativeSeparators(QDir(c->installDir()).filePath(path)); };
    const auto native = [](QString value) { return QDir::toNativeSeparators(value.replace(QLatin1Char('\\'), QLatin1Char('/'))); };
    QCOMPARE(native(chosen.value(QStringLiteral("CLANCY_SDL_PATH"))), inInstall(QStringLiteral("bin/sdl")));
    for (const char* name : {"CLANCY_OWNED", "CLANCY_SHADER_REPLACE"})
        QVERIFY2(c->clearEnvironment.contains(QString::fromLatin1(name)), name);
    for (const RunnerSpec::Option& o : c->options) {
        for (const auto& [name, value] : o.environment)
            QVERIFY2(!name.contains(QLatin1String("OWNED")), qPrintable(o.key));
    }
    for (const RunnerSpec::Setting& s : c->settings)
        QVERIFY2(!s.variable.contains(QLatin1String("OWNED")), qPrintable(s.key));
    for (const auto& [name, value] : c->environment)
        QVERIFY2(!name.contains(QLatin1String("OWNED")), qPrintable(name));
}

// larp (AMD) starts the way its package's bin/launch2.ps1 does: larp's launch, plus the options.ini and
// launcher.ini switches that script turns into LARP_* variables, each unset at its default so the card decides;
// Intel's XeSS frame generation files are fetched where larp.exe looks for them, LARP_OWNED never reaches it,
// its withdrawn and test releases are never offered, and an update empties the translated shaders.
void TestRunners::larpAmdLaunchesAsItsRelease()
{
    const RunnerSpec* l = Runners::find(QStringLiteral("larp-amd"));
    QVERIFY(l);
    QCOMPARE(l->repo, QStringLiteral("iceboerg00/larp-amd"));
    QCOMPARE(l->executable, QStringLiteral("bin/larp.exe"));
    // withdrawn after its repository was taken down: recommended for no card, and installed copies keep running
    QVERIFY(l->retired());
    QCOMPARE(l->recommendFor, RunnerSpec::Vendor::Any);
    QVERIFY(!l->isBrokenVersion(l->releaseTag));
    for (const char* tag : {"v2026.12.05-amd-4", "v2026.12.05-amd-4.1", "v2026.12.05-amd-rdna2-test", "v2026.12.05-amd-rdna2-test2", "v2026.12.05-amd-rdna2-test3"})
        QVERIFY2(l->isBrokenVersion(QLatin1String(tag)), tag);
    QCOMPARE(l->clearOnVersionChange, (QStringList{QStringLiteral("{runnerDir}/cache/shaders"), QStringLiteral("{runnerDir}/cache/pipelines")}));

    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = l->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = l->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(l->runArguments(lockhart, {{QStringLiteral("streamBudget"), true}}, {}),
             (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--stream-budget"), QStringLiteral("2000"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(l->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}}, {}), (start + QStringList{QStringLiteral("series-x")}));

    auto larpNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("LARP_")))
                names << name;
        names.sort();
        return names;
    };
    qputenv("LARP_HEAP_FIRST_LANE", "1");
    qputenv("LARP_HOST_MAX_WAVE", "32");
    qputenv("LARP_SHADER_REPLACE", "0");
    qputenv("LARP_OWNED", "9PN4LLBR8RCH");
    const QProcessEnvironment defaults = l->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = l->processEnvironment(lockhart,
                                                             {{QStringLiteral("darnerMouse"), true}, {QStringLiteral("gpuDebug"), false}, {QStringLiteral("fgHudInFrames"), true},
                                                              {QStringLiteral("pipelineHold"), true}, {QStringLiteral("keepGameTaa"), true}, {QStringLiteral("bindingsOnly"), true},
                                                              {QStringLiteral("fgEdgeFade"), true}, {QStringLiteral("fgCarFixOff"), true}, {QStringLiteral("deferLists"), false},
                                                              {QStringLiteral("hdr"), true}},
                                                             false,
                                                             {{QStringLiteral("heapFirstLane"), QStringLiteral("0")}, {QStringLiteral("waveLanes"), QStringLiteral("64")},
                                                              {QStringLiteral("fsrFgVersion"), QStringLiteral("3.1")}, {QStringLiteral("frameRate"), QStringLiteral("40")},
                                                              {QStringLiteral("cpuCores"), QStringLiteral("free")}, {QStringLiteral("compileThreads"), QStringLiteral("8")},
                                                              {QStringLiteral("antiLag2"), QStringLiteral("0")}, {QStringLiteral("prompts"), QStringLiteral("keys")},
                                                              {QStringLiteral("xessFg"), QStringLiteral("2")}, {QStringLiteral("hdrPaperWhite"), QStringLiteral("200")},
                                                              {QStringLiteral("perfOverlay"), QStringLiteral("mini")}, {QStringLiteral("pipelineWait"), QStringLiteral("8")},
                                                              {QStringLiteral("recordPriority"), QStringLiteral("off")}, {QStringLiteral("listPriority"), QStringLiteral("highest")},
                                                              {QStringLiteral("joinWake"), QStringLiteral("1")}, {QStringLiteral("unpackThreads"), QStringLiteral("8")}});
    qunsetenv("LARP_HEAP_FIRST_LANE");
    qunsetenv("LARP_HOST_MAX_WAVE");
    qunsetenv("LARP_SHADER_REPLACE");
    qunsetenv("LARP_OWNED");
    // 4.7.3's launch2.ps1: GPU crash data on, every CPU thread building the shaders, no screen-edge fade, the
    // recording threads raised and the draw lists translated by larp's threads by default; HUD-less frame
    // generation and the car fix left to larp.exe (on unless set to 0), and no frame-rate cap unless one is chosen
    QCOMPARE(larpNames(defaults), (QStringList{QStringLiteral("LARP_CACHE_DIR"), QStringLiteral("LARP_D3D12_DRED"), QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DEFER_LISTS"),
                                               QStringLiteral("LARP_DLSS_PATH"), QStringLiteral("LARP_FG_EDGE_FIX"), QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_PRELOAD_THREADS"),
                                               QStringLiteral("LARP_RECORD_PRIORITY")}));
    QCOMPARE(defaults.value(QStringLiteral("LARP_D3D12_DRED")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_PRELOAD_THREADS")), QStringLiteral("max"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_FG_EDGE_FIX")), QStringLiteral("0"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_RECORD_PRIORITY")), QStringLiteral("on"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_DEFER_LISTS")), QStringLiteral("1"));
    QCOMPARE(larpNames(chosen), (QStringList{QStringLiteral("LARP_ANTILAG2"), QStringLiteral("LARP_BINDINGS_ONLY"), QStringLiteral("LARP_CACHE_DIR"), QStringLiteral("LARP_CORES"),
                                             QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_PATH"), QStringLiteral("LARP_DSTORAGE_WORKERS"), QStringLiteral("LARP_FG_CAR_FIX"),
                                             QStringLiteral("LARP_FG_EDGE_FIX"), QStringLiteral("LARP_FG_HUDLESS"), QStringLiteral("LARP_FRAME_RATE"), QStringLiteral("LARP_FSR_FG_VERSION"),
                                             QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_HDR"), QStringLiteral("LARP_HDR_PAPER_WHITE"), QStringLiteral("LARP_HEAP_FIRST_LANE"),
                                             QStringLiteral("LARP_HOST_MAX_WAVE"), QStringLiteral("LARP_JOIN_WAKE"), QStringLiteral("LARP_KEEP_GAME_TAA"), QStringLiteral("LARP_MNK"),
                                             QStringLiteral("LARP_PERF_OVERLAY"), QStringLiteral("LARP_PIPELINE_HOLD"), QStringLiteral("LARP_PIPELINE_WAIT_MS"),
                                             QStringLiteral("LARP_PRELOAD_THREADS"), QStringLiteral("LARP_PROMPTS"), QStringLiteral("LARP_RECORD_PRIORITY"),
                                             QStringLiteral("LARP_THIN_PRIORITY"), QStringLiteral("LARP_XESS_FG")}));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FG_EDGE_FIX")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FG_CAR_FIX")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_RECORD_PRIORITY")), QStringLiteral("off"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_XESS_FG")), QStringLiteral("2"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_HDR")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_HDR_PAPER_WHITE")), QStringLiteral("200"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PERF_OVERLAY")), QStringLiteral("mini"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PIPELINE_WAIT_MS")), QStringLiteral("8"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_THIN_PRIORITY")), QStringLiteral("highest"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_JOIN_WAKE")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_DSTORAGE_WORKERS")), QStringLiteral("8"));
    QVERIFY(l->clearEnvironment.contains(QStringLiteral("LARP_OWNED")));
    // larp.exe loads Intel's frame generation DLLs from xess\ beside it, where launch2.ps1 downloads them
    QStringList fetched;
    for (const RunnerSpec::Fetch& f : l->fetches)
        fetched << f.to;
    for (const char* to : {"bin/xess/libxess_fg.dll", "bin/xess/libxell.dll", "bin/xess/LICENSE.txt"})
        QVERIFY2(fetched.contains(QLatin1String(to)), to);
    QCOMPARE(chosen.value(QStringLiteral("LARP_HEAP_FIRST_LANE")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_HOST_MAX_WAVE")), QStringLiteral("64"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FSR_FG_VERSION")), QStringLiteral("3.1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FRAME_RATE")), QStringLiteral("40"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_MNK")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_BINDINGS_ONLY")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FG_HUDLESS")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PIPELINE_HOLD")), QStringLiteral("drawn"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_KEEP_GAME_TAA")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_CORES")), QStringLiteral("free"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PRELOAD_THREADS")), QStringLiteral("8"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_ANTILAG2")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PROMPTS")), QStringLiteral("keys"));
    // its tags were dated until 4.5.1 and sort above amd-4.6.1, so a copy at one is offered the pin
    QVERIFY(!l->isSupersededVersion(l->releaseTag));
    QVERIFY(l->isSupersededVersion(QStringLiteral("v2026.12.06-amd-4.5.1")));
}

// larp (GIMZZY) starts the way its package's bin/launch.ps1 does, from inside the package's one
// top-level folder: larp's launch, the resolution its menu always passes, and its options.ini
// switches as LARP_* variables, each unset at its default; nothing inherited reaches it.
void TestRunners::larpGimzzyLaunchesAsItsPackage()
{
    const RunnerSpec* g = Runners::find(QStringLiteral("larp-gimzzy"));
    QVERIFY(g);
    QCOMPARE(g->executable, QStringLiteral("Gimzzy-Larp1/bin/larp.exe"));
    QCOMPARE(g->recommendFor, RunnerSpec::Vendor::Nvidia);
    QVERIFY(g->repo.isEmpty());
    QCOMPARE(g->clearOnVersionChange, (QStringList{QStringLiteral("{runnerDir}/cache/shaders"), QStringLiteral("{runnerDir}/cache/pipelines")}));
    const QString exe = QDir::toNativeSeparators(QStringLiteral("/g/Game.exe"));
    const auto lockhart = g->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const auto anaconda = g->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    const QStringList start{QStringLiteral("run"), exe, QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(g->runArguments(lockhart, {{QStringLiteral("streamBudget"), true}}, {}),
             (start + QStringList{QStringLiteral("series-s"), QStringLiteral("--stream-budget"), QStringLiteral("2000"), QStringLiteral("--"), QStringLiteral("-skipToIIS")}));
    QCOMPARE(g->runArguments(anaconda, {{QStringLiteral("skipIntro"), false}}, {}), (start + QStringList{QStringLiteral("series-x")}));

    auto larpNames = [](const QProcessEnvironment& env) {
        QStringList names;
        for (const QString& name : env.keys())
            if (name.startsWith(QLatin1String("LARP_")))
                names << name;
        names.sort();
        return names;
    };
    qputenv("LARP_MFG_UNLOCKER", "C:/elsewhere/MFGUnlocker.dll");
    qputenv("LARP_MFG_UNLOCKER_DLL", "C:/elsewhere/MFGUnlocker.dll");
    qputenv("LARP_OWNED", "ADDON1,ADDON2");
    qputenv("LARP_RAY_TRACING", "off");
    qputenv("LARP_PIPELINE_WAIT", "0");
    qputenv("LARP_SAMPLER_ORDER", "0");
    qputenv("LARP_WEATHER_FIX", "1");
    qputenv("LARP_HDR", "1");
    const QProcessEnvironment defaults = g->processEnvironment(lockhart, {}, false);
    const QProcessEnvironment chosen = g->processEnvironment(lockhart, {{QStringLiteral("keyboard"), false}, {QStringLiteral("skipShaderWait"), true},
                                                                        {QStringLiteral("ultraGraphics"), true}, {QStringLiteral("authorSwitches"), false},
                                                                        {QStringLiteral("safeStart"), true}, {QStringLiteral("detailedLog"), true}}, false,
                                                             {{QStringLiteral("resolution"), QStringLiteral("3440x1440")}, {QStringLiteral("rayTracing"), QStringLiteral("reduced")},
                                                              {QStringLiteral("recordingThreads"), QStringLiteral("5")}, {QStringLiteral("frameRate"), QStringLiteral("40")}});
    const QProcessEnvironment rows = g->processEnvironment(lockhart, {{QStringLiteral("hdr10"), true}, {QStringLiteral("firstPerson"), true},
                                                                       {QStringLiteral("mfgUnlocker"), true}, {QStringLiteral("padsThroughSdl"), true}}, false,
                                                           {{QStringLiteral("frameRate"), QStringLiteral("144")}, {QStringLiteral("weatherFix"), QStringLiteral("0")},
                                                            {QStringLiteral("dlssModel"), QStringLiteral("K")}});
    qunsetenv("LARP_WEATHER_FIX");
    qunsetenv("LARP_HDR");
    qunsetenv("LARP_MFG_UNLOCKER");
    qunsetenv("LARP_MFG_UNLOCKER_DLL");
    qunsetenv("LARP_OWNED");
    qunsetenv("LARP_RAY_TRACING");
    qunsetenv("LARP_PIPELINE_WAIT");
    qunsetenv("LARP_SAMPLER_ORDER");
    // V4.8's launch.ps1: bin\extra-env.txt's seven switches and no frame-rate cap or size of its own (F10's);
    // the samplers' fixed order is larp.exe's own default since V4.8, so it is cleared like the rest
    const QStringList author = QStringList{QStringLiteral("LARP_ASYNC_GRACE"), QStringLiteral("LARP_AUDIO_BUFFER_MS"), QStringLiteral("LARP_COMPILE_ASYNC"), QStringLiteral("LARP_KEEP_SIBLINGS"), QStringLiteral("LARP_SLFG_MATRICES"), QStringLiteral("LARP_URGENT_HELP"), QStringLiteral("LARP_URGENT_THREADS")};
    const QStringList always{QStringLiteral("LARP_CACHE_DIR"), QStringLiteral("LARP_DATA_DIR"), QStringLiteral("LARP_DLSS_PATH"), QStringLiteral("LARP_FSR_PATH"), QStringLiteral("LARP_MFG_UNLOCKER"), QStringLiteral("LARP_OWNED")};
    QStringList atDefaults = always + author + QStringList{QStringLiteral("LARP_MNK_BINDINGS")};
    atDefaults.sort();
    QCOMPARE(larpNames(defaults), atDefaults);
    // nothing the launcher inherited reaches the run: LARP_OWNED is always none, an id no add-on has, so no add-on
    // is owned by V4.8 or by an older copy still installed (4.0.0 took two paid add-ons' ids when it was unset),
    // and the fetched MFG Unlocker stays off unless chosen
    QVERIFY(g->clearEnvironment.contains(QStringLiteral("LARP_SAMPLER_ORDER")));
    for (const auto& variable : g->environment)
        QVERIFY(variable.first != QLatin1String("LARP_SAMPLER_ORDER"));
    for (const QProcessEnvironment& env : {defaults, chosen, rows})
        QCOMPARE(env.value(QStringLiteral("LARP_OWNED")), QStringLiteral("none"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_MFG_UNLOCKER")), QStringLiteral("off"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_COMPILE_ASYNC")), QStringLiteral("1"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_AUDIO_BUFFER_MS")), QStringLiteral("250"));
    QCOMPARE(defaults.value(QStringLiteral("LARP_ASYNC_GRACE")), QStringLiteral("8"));
    const QString bin = QDir(g->installDir()).filePath(QStringLiteral("Gimzzy-Larp1/bin"));
    auto slashes = [](QString path) { return path.replace(QLatin1Char('\\'), QLatin1Char('/')); };
    QCOMPARE(slashes(defaults.value(QStringLiteral("LARP_MNK_BINDINGS"))), slashes(bin + QStringLiteral("/bindings.ini")));
    QCOMPARE(slashes(defaults.value(QStringLiteral("LARP_DLSS_PATH"))), slashes(bin + QStringLiteral("/dlss")));
    // the package's Safe start, with the extra switches off as it skips extra-env.txt, and the detailed log
    QStringList safe = always + QStringList{QStringLiteral("LARP_CARD_TIMES"), QStringLiteral("LARP_DEFAULTS"), QStringLiteral("LARP_FRAME_RATE"), QStringLiteral("LARP_GRAPHICS"), QStringLiteral("LARP_LOG"), QStringLiteral("LARP_PIPELINE_STARTUP_WAIT"), QStringLiteral("LARP_QUEUE_LOCK"), QStringLiteral("LARP_RAY_TRACING"), QStringLiteral("LARP_RESOLUTION"), QStringLiteral("LARP_SUBRENDER_WORKERS")};
    safe.sort();
    QCOMPARE(larpNames(chosen), safe);
    QCOMPARE(chosen.value(QStringLiteral("LARP_QUEUE_LOCK")), QStringLiteral("1"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_RESOLUTION")), QStringLiteral("3440x1440"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_RAY_TRACING")), QStringLiteral("reduced"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_SUBRENDER_WORKERS")), QStringLiteral("5"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_FRAME_RATE")), QStringLiteral("40"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_PIPELINE_STARTUP_WAIT")), QStringLiteral("0"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_GRAPHICS")), QStringLiteral("ultra"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_DEFAULTS")), QStringLiteral("off"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_LOG")), QStringLiteral("info,larp=trace"));
    QCOMPARE(chosen.value(QStringLiteral("LARP_CARD_TIMES")), QStringLiteral("1"));
    // larp.exe's own weather fix stays on unless turned off, and HDR10, first person and the DLSS model only when chosen
    QStringList withRows = always + author + QStringList{QStringLiteral("LARP_DLSS_PRESET"), QStringLiteral("LARP_DS_HID"), QStringLiteral("LARP_FIRST_PERSON"), QStringLiteral("LARP_FRAME_RATE"), QStringLiteral("LARP_HDR"), QStringLiteral("LARP_MNK_BINDINGS"), QStringLiteral("LARP_WEATHER_FIX")};
    withRows.sort();
    QCOMPARE(larpNames(rows), withRows);
    QCOMPARE(rows.value(QStringLiteral("LARP_MFG_UNLOCKER")), QStringLiteral("on"));
    QCOMPARE(rows.value(QStringLiteral("LARP_DS_HID")), QStringLiteral("0"));
    QCOMPARE(rows.value(QStringLiteral("LARP_FRAME_RATE")), QStringLiteral("144"));
    QCOMPARE(rows.value(QStringLiteral("LARP_WEATHER_FIX")), QStringLiteral("0"));
    QCOMPARE(rows.value(QStringLiteral("LARP_DLSS_PRESET")), QStringLiteral("K"));
    QCOMPARE(rows.value(QStringLiteral("LARP_HDR")), QStringLiteral("1"));
    QCOMPARE(rows.value(QStringLiteral("LARP_FIRST_PERSON")), QStringLiteral("on"));
    // a clean driver install removes the NVIDIA setting: it is checked before every Play
    QCOMPARE(g->setup.size(), 1);
    QVERIFY(g->setup.first().checkEveryPlay);
}

// VIctory-LITE publishes no release, so it is a pinned commit built on this PC, and its switches come
// from its own sources.
void TestRunners::victoryLite()
{
    const QString gameExe = QStringLiteral("C:/Games/My Dump/game_scarlett_master.exe");
    const RunnerSpec* lite = Runners::find(QStringLiteral("victory-lite"));
    QVERIFY(lite);
    QCOMPARE(lite->repo, QStringLiteral("vix0e0e/VIctory-LITE"));
    QCOMPARE(lite->licence, QStringLiteral("GPL-3.0"));
    QCOMPARE(lite->install, RunnerSpec::Install::BuildFromSource);
    QCOMPARE(lite->commit, QStringLiteral("7b26ecbae1ada4f6015503439c1bba134f3b0213"));
    QCOMPARE(lite->tree, QStringLiteral("afa3dba71e2ba0837d549af191148f0fdfa190e2"));
    QVERIFY(lite->isPinned());
    QCOMPARE(lite->executable, QStringLiteral("victory.exe"));
    QCOMPARE(lite->buildSteps.size(), 1);
    QCOMPARE(lite->buildSteps.first(), (QStringList{QStringLiteral("cargo"), QStringLiteral("build"), QStringLiteral("--locked"), QStringLiteral("--release"), QStringLiteral("-p"),
                                                 QStringLiteral("victory"), QStringLiteral("--features"), QStringLiteral("diagnostics"), QStringLiteral("--bins"),
                                                 QStringLiteral("--target"), QStringLiteral("x86_64-pc-windows-msvc")}));
    QCOMPARE(lite->artifacts.size(), 1);
    QCOMPARE(lite->artifacts.first().first, QStringLiteral("x86_64-pc-windows-msvc/release/victory.exe"));
    QCOMPARE(lite->artifacts.first().second, QStringLiteral("victory.exe"));
    QVERIFY(lite->buildNote.contains(QStringLiteral("long build")));
    QVERIFY(lite->note.contains(QStringLiteral("hardware mesh shaders")));
    // its own 4 GB command line: always a Series S, as its Play-4GB-VRAM.cmd starts it, and declared
    // so the console row is pinned instead of silently ignored
    QCOMPARE(lite->consoleOnly, QStringLiteral("lockhart"));
    QVERIFY(lite->pinsConsole());
    const auto liteTokens = lite->tokens(QStringLiteral("/g"), gameExe, QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    QCOMPARE(RunnerSpec::expand(lite->launchArgs, liteTokens),
             (QStringList{QStringLiteral("run"), QDir::toNativeSeparators(gameExe), QStringLiteral("--console"), QStringLiteral("series-s"), QStringLiteral("--execute")}));
    // the switches are its own, each read from the environment for this game only
    QCOMPARE(lite->settings.size(), 10);
    QStringList declared;
    for (const RunnerSpec::Setting& setting : lite->settings) {
        QCOMPARE(setting.values.first(), QString()); // Default: nothing set, the profile's value stays
        QCOMPARE(setting.labels.size(), setting.values.size());
        QVERIFY(setting.arguments.isEmpty());
        declared << setting.variable;
    }
    QCOMPARE(declared, (QStringList{QStringLiteral("VICTORY_RENDER_SCALE"), QStringLiteral("VICTORY_DISPLAY_MODE"),
                                    QStringLiteral("VICTORY_TEXTURE_MAX_DIM"), QStringLiteral("VICTORY_TEXTURE_PRESSURE_CAP"), QStringLiteral("VICTORY_SHARPEN"),
                                    QStringLiteral("VICTORY_MAX_ANISO"), QStringLiteral("VICTORY_AMBIENT"), QStringLiteral("VICTORY_MOUSE_SENS"),
                                    QStringLiteral("VICTORY_MOUSE_INVERT_Y"), QStringLiteral("VICTORY_WINDOW_MAX")}));
    QCOMPARE(lite->options.size(), 2); // its HUD and its 8 GB RAM profile: liteSettingsReachItsRuns
    QVERIFY(lite->settingEnvironment({}).isEmpty());
    const auto chosen = lite->settingEnvironment({{QStringLiteral("renderScale"), QStringLiteral("0.75")},
                                                  {QStringLiteral("texturePressure"), QStringLiteral("0")},
                                                  {QStringLiteral("textureMaxDim"), QStringLiteral("not a value it declares")}});
    QCOMPARE(chosen.size(), 2); // a value the runner does not declare is the runner's own default
    QVERIFY2(chosen.contains(qMakePair(QStringLiteral("VICTORY_RENDER_SCALE"), QStringLiteral("0.75"))), qPrintable(lite->settings.first().variable));
    QVERIFY2(chosen.contains(qMakePair(QStringLiteral("VICTORY_TEXTURE_PRESSURE_CAP"), QStringLiteral("0"))), qPrintable(lite->settings.at(3).variable));
    // its environment is its Play-4GB-VRAM.cmd profile, so an unchanged setting keeps those values
    QStringList liteEnv;
    for (const auto& [key, value] : lite->environment)
        liteEnv << key + QLatin1Char('=') + QDir::fromNativeSeparators(RunnerSpec::expand(value, liteTokens));
    QVERIFY2(liteEnv.contains(QStringLiteral("VICTORY_DISPLAY_MODE=1920x1080")), qPrintable(liteEnv.join(QLatin1Char(' '))));
    QVERIFY2(liteEnv.contains(QStringLiteral("VICTORY_RENDER_SCALE=0.5")), qPrintable(liteEnv.join(QLatin1Char(' '))));
    QVERIFY2(liteEnv.contains(QStringLiteral("VICTORY_TEXTURE_MAX_DIM=512")), qPrintable(liteEnv.join(QLatin1Char(' '))));
    QVERIFY2(liteEnv.contains(QStringLiteral("VICTORY_TEXTURE_PRESSURE_CAP=1")), qPrintable(liteEnv.join(QLatin1Char(' '))));
    QString skip;
    for (const QString& entry : liteEnv) {
        if (entry.startsWith(QStringLiteral("VICTORY_SKIP_PIPELINES=")))
            skip = entry;
    }
    QVERIFY2(skip.split(QLatin1Char(',')).size() >= 40, qPrintable(skip)); // its non-ray-tracing skip list
    QCOMPARE(lite->recommendFor, RunnerSpec::Vendor::Any);
    QCOMPARE(lite->recommendMinVramBytes, 2 * kGb);
    QCOMPARE(lite->recommendMaxVramBytes, 6 * kGb);
    QCOMPARE(lite->recommendMinRamBytes, 14 * kGb);
}

// VIctory's Play command can otherwise hide a full first-start preload when frame generation is on.
// The launcher owns that work in its Warm-up page, so every VIctory process gets the opt-out.
void TestRunners::victoryRunnersDisableOwnPreload()
{
    const QByteArray old = qgetenv("VICTORY_WARMUP_RESTART");
    const auto restore = qScopeGuard([&] {
        if (old.isEmpty())
            qunsetenv("VICTORY_WARMUP_RESTART");
        else
            qputenv("VICTORY_WARMUP_RESTART", old);
    });
    qputenv("VICTORY_WARMUP_RESTART", "30");
    for (const char* id : {"sandbar", "victory-lite"}) {
        const RunnerSpec* spec = Runners::find(QString::fromLatin1(id));
        QVERIFY(spec);
        const auto tokens = spec->tokens(QString(), QString(), QString(), QStringLiteral("lockhart"), 0);
        const QProcessEnvironment env = spec->processEnvironment(tokens, {}, false);
        QVERIFY2(env.value(QStringLiteral("VICTORY_WARMUP_RESTART")) == QStringLiteral("0"), id);
    }
    qunsetenv("VICTORY_WARMUP_RESTART");
    for (const char* id : {"larp", "darner"}) {
        const RunnerSpec* other = Runners::find(QString::fromLatin1(id));
        QVERIFY(other);
        const auto tokens = other->tokens(QString(), QString(), QString(), QStringLiteral("lockhart"), 0);
        QVERIFY2(!other->processEnvironment(tokens, {}, false).contains(QStringLiteral("VICTORY_WARMUP_RESTART")), id);
    }
}

// The Direct3D 12 runtime Windows 10 does not have: the gate that refuses to start a runner until the
// file its program needs is beside it. The OS is faked here, as the screenshot lever does.
void TestRunners::runnerRuntimeOnWindows10()
{
    const RunnerSpec* lite = Runners::find(QStringLiteral("victory-lite"));
    QVERIFY(lite);
    QCOMPARE(lite->runtimeFile, QStringLiteral("D3D12/D3D12Core.dll"));
    QVERIFY(lite->runtimeHint.contains(QStringLiteral("1.620.2")));
    // a second runner that needs the same file in its own folder, with a hint of its own
    RunnerSpec other = *lite;
    other.id = QStringLiteral("runtime-fixture");
    other.runtimeHint = QStringLiteral("Run its get-d3d12 once.");

    const QByteArray oldBuild = qgetenv("XSEMU_WINDOWS_BUILD");
    const auto restore = qScopeGuard([&] {
        if (oldBuild.isEmpty())
            qunsetenv("XSEMU_WINDOWS_BUILD");
        else
            qputenv("XSEMU_WINDOWS_BUILD", oldBuild);
    });
    qputenv("XSEMU_WINDOWS_BUILD", "22631");
    QVERIFY(lite->runtimeProblem().isEmpty()); // Windows 11: its own Direct3D 12 is new enough
    qputenv("XSEMU_WINDOWS_BUILD", "19045");
    const QString problem = lite->runtimeProblem();
    QVERIFY2(!problem.isEmpty(), "Windows 10 needs the file");
    QVERIFY2(problem.contains(QDir::toNativeSeparators(QDir(lite->installDir()).filePath(QStringLiteral("D3D12/D3D12Core.dll")))), qPrintable(problem));
    QVERIFY2(problem.contains(lite->runtimeHint), qPrintable(problem));
    QVERIFY2(other.runtimeProblem().contains(QStringLiteral("get-d3d12")), qPrintable(other.runtimeProblem()));

    // the file where the program looks for it ends the refusal, for that runner only
    const QString dir = QDir(lite->installDir()).filePath(QStringLiteral("D3D12"));
    QVERIFY(QDir().mkpath(dir));
    QFile dll(QDir(dir).filePath(QStringLiteral("D3D12Core.dll")));
    QVERIFY(dll.open(QIODevice::WriteOnly));
    dll.write("a stand-in, not Microsoft's file");
    dll.close();
    QVERIFY(lite->runtimeProblem().isEmpty());
    QVERIFY(!other.runtimeProblem().isEmpty()); // its own folder still has none
    const QString otherDir = QDir(other.installDir()).filePath(QStringLiteral("D3D12"));
    QVERIFY(QDir().mkpath(otherDir));
    QFile otherDll(QDir(otherDir).filePath(QStringLiteral("D3D12Core.dll")));
    QVERIFY(otherDll.open(QIODevice::WriteOnly));
    otherDll.write("a stand-in, not Microsoft's file");
    otherDll.close();
    QVERIFY(other.runtimeProblem().isEmpty());
    qunsetenv("XSEMU_WINDOWS_BUILD");
    QDir(QDir(lite->dataDir())).removeRecursively();
    QDir(QDir(other.dataDir())).removeRecursively();
}

// Which GPUs can draw the world at all with the VIctory forks: mesh shaders and shader model 6.6.
void TestRunners::meshShaderFamilies()
{
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 1650")));
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce RTX 3060")));
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce RTX 5090")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 1080")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 970")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QStringLiteral("NVIDIA Quadro P4000")));
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 6600")));
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 7900 XTX")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 580")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX Vega 64")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 5700 XT")));
    QVERIFY(Runners::gpuRunsMeshShaders(Runners::kVendorIntel, QStringLiteral("Intel Arc A770")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorIntel, QStringLiteral("Intel Iris Xe Graphics")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorIntel, QStringLiteral("Intel UHD Graphics 770")));
    QVERIFY(!Runners::gpuRunsMeshShaders(Runners::kVendorNvidia, QString()));

    // and through the recommendation: the low-VRAM window never offers it to a card that cannot draw
    auto all = [](const QString&) { return true; };
    const auto rec = [&all](quint32 vendor, const QString& name, int vramGb) {
        return Runners::recommend(vendor, name, quint64(vramGb) * kGb, 16 * kGb, all).runnerId;
    };
    QCOMPARE(rec(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 1650"), 4), QStringLiteral("victory-lite"));
    QCOMPARE(rec(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 6600"), 6), QStringLiteral("victory-lite"));
    QCOMPARE(rec(Runners::kVendorIntel, QStringLiteral("Intel Arc A770"), 6), QStringLiteral("victory-lite"));
    QCOMPARE(rec(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 1080"), 4), QStringLiteral("larp"));
    QCOMPARE(rec(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 580"), 4), QString());
    QCOMPARE(rec(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX Vega 64"), 4), QString());
    QCOMPARE(rec(Runners::kVendorIntel, QStringLiteral("Intel Iris Xe Graphics"), 6), QString());
}

void TestRunners::reportedMeshShaderSupport()
{
    const auto lite = [](const QString& id) { return id == QLatin1String("victory-lite"); };
    const auto pick = [&lite](const QString& name, std::optional<bool> support) {
        return Runners::recommend(Runners::kVendorAmd, name, 4 * kGb, 16 * kGb, lite,
                                  {26100, GpuUploadHeaps::Unknown, support}).runnerId;
    };

    // A mobile suffix confuses the name check. A driver answer wins in both directions.
    const QString mobile = QStringLiteral("AMD Radeon RX 6500M");
    const QString desktop = QStringLiteral("AMD Radeon RX 6600");
    QCOMPARE(pick(mobile, true), QStringLiteral("victory-lite"));
    QVERIFY(pick(desktop, false).isEmpty());
    QVERIFY(pick(mobile, std::nullopt).isEmpty());
    QCOMPARE(pick(desktop, std::nullopt), QStringLiteral("victory-lite"));
}

// A game runs with what it chose while that names a runner, else the default. A choice that names no
// runner any more (the XSEmu Cores 0.3.0 offered, or a runner the catalog dropped) is passed over, never
// rewritten: the default takes its place, then the first installed runner, then none, and the stored
// settings stay as they were. A dropped runner's copy left on disk is not a runner the launcher runs.
void TestRunners::defaultRunnerFallsBackToARunner()
{
    QTemporaryDir dir;
    const QByteArray env = qgetenv("XSEMU_RUNNERS_DIR");
    qputenv("XSEMU_RUNNERS_DIR", dir.filePath(QStringLiteral("runners")).toUtf8());
    Game game;
    game.folder = dir.filePath(QStringLiteral("Signal Garden"));
    game.identityName = QStringLiteral("Fixture.SignalGarden");
    const QString titleId = game.titleId();
    const QString olderTitle = QStringLiteral("22222222");
    // an install as RunnerInstall leaves one: the program, and runner.json beside its folder
    const auto seedInstall = [](const QString& id, const QString& dataDir, const QString& installDir, const QString& executable, const QString& version) {
        const QString program = QDir(installDir).filePath(executable);
        QVERIFY(QDir().mkpath(QFileInfo(program).absolutePath()));
        QFile exe(program);
        QVERIFY(exe.open(QIODevice::WriteOnly));
        exe.write("engine");
        exe.close();
        QFile rec(QDir(dataDir).filePath(QStringLiteral("runner.json")));
        QVERIFY(rec.open(QIODevice::WriteOnly));
        rec.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), id}, {QStringLiteral("version"), version}, {QStringLiteral("executable"), executable}}).toJson());
    };
    {
        AppSettings settings(dir.filePath(QStringLiteral("settings.ini")));
        settings.setDefaultRunner(QStringLiteral("victory-nvidia"));
        settings.setGameOverride(titleId, QStringLiteral("runner"), QStringLiteral("kelvaroq"));
        settings.setGameOverride(olderTitle, QStringLiteral("runner"), QStringLiteral("xsemu"));
        RunnerManager m;
        m.setSettings(&settings);
        ProcessGate gate;
        EmulatorController emu(settings, gate);
        emu.setRunners(&m);

        // nothing installed: no runner, so Play asks the player to pick one
        QVERIFY(m.defaultRunner(settings).isEmpty());
        QVERIFY(m.runnerFor(settings, titleId).isEmpty());
        QVERIFY(m.runnerFor(settings, olderTitle).isEmpty());
        QVERIFY(m.runnerFor(settings, QStringLiteral("11111111")).isEmpty());
        QVERIFY(!emu.runnerFor(game));
        QCOMPARE(emu.checkLaunch(game).problem, EmulatorController::LaunchCheck::Problem::NoRunner);

        // the runner the game chose left the catalog, but its copy is still on disk: not a runner here,
        // so with no runner of the catalog installed there is still none to play with
        QVERIFY(!Runners::find(QStringLiteral("kelvaroq")));
        const QString leftDir = Paths::runnerDir(QStringLiteral("kelvaroq"));
        seedInstall(QStringLiteral("kelvaroq"), leftDir, QDir(leftDir).filePath(QStringLiteral("app")), QStringLiteral("native/engine"), QStringLiteral("v1.0"));
        QVERIFY(QFileInfo::exists(QDir(leftDir).filePath(QStringLiteral("runner.json"))));
        QVERIFY(!m.isRunnable(QStringLiteral("kelvaroq")));
        QVERIFY(m.defaultRunner(settings).isEmpty());
        QVERIFY(m.runnerFor(settings, titleId).isEmpty());
        QVERIFY(!emu.runnerFor(game));
        QCOMPARE(emu.checkLaunch(game).problem, EmulatorController::LaunchCheck::Problem::NoRunner);

        // one installed runner of the catalog: the game and the default both fall back to it
        const RunnerSpec* k = Runners::find(QStringLiteral("sandbar"));
        QVERIFY(k);
        seedInstall(k->id, k->dataDir(), k->installDir(), k->executable, k->pinnedVersion());
        QVERIFY(m.isRunnable(k->id));
        QVERIFY(!m.isRunnable(QStringLiteral("kelvaroq")));
        QCOMPARE(m.defaultRunner(settings), k->id);
        QCOMPARE(m.runnerFor(settings, titleId), k->id);
        QCOMPARE(m.runnerFor(settings, olderTitle), k->id);
        QVERIFY(emu.runnerFor(game));
        QCOMPARE(emu.runnerFor(game)->id, k->id);
        QVERIFY(emu.checkLaunch(game).problem != EmulatorController::LaunchCheck::Problem::NoRunner);

        // a default the player chose wins over the fallback, installed or not
        settings.setDefaultRunner(QStringLiteral("darner"));
        QCOMPARE(m.runnerFor(settings, titleId), QStringLiteral("darner"));
        settings.setDefaultRunner(QStringLiteral("victory-nvidia"));

        // the stored choices are untouched
        QCOMPARE(settings.defaultRunner(), QStringLiteral("victory-nvidia"));
        QCOMPARE(settings.runnerFor(titleId), QStringLiteral("kelvaroq"));
        QCOMPARE(settings.runnerFor(olderTitle), QStringLiteral("xsemu"));
    }
    resetLocations();
    qputenv("XSEMU_RUNNERS_DIR", env);
}

// Darner: its author's repository is on the community mirror now, with no releases
// yet, so the pinned exe comes from its mirrors (the copy of its gone Codeberg home serves it), pinned by
// its SHA-256, and the update check asks the same homes in the same order. Its switches are DARNER_*, its home
// is its own runner folder, MFG Unlocker stays off.
void TestRunners::darnerRunner()
{
    const RunnerSpec* dn = Runners::find(QStringLiteral("darner"));
    QVERIFY(dn);
    QVERIFY(dn->replacedBy.isEmpty());

    // the pin: one exe from the tag's release, from the first of its homes that serves it, by its SHA-256
    QCOMPARE(dn->install, RunnerSpec::Install::ReleaseAsset);
    QVERIFY(!dn->releaseTag.isEmpty());
    QVERIFY(QRegularExpression(QStringLiteral("^[0-9a-f]{64}$")).match(dn->assetSha256).hasMatch());
    QCOMPARE(dn->executable, QStringLiteral("darner.exe"));
    QCOMPARE(dn->assetName, dn->executable);
    const QString release = QStringLiteral("/releases/download/") + dn->releaseTag + QStringLiteral("/darner.exe");
    QCOMPARE(dn->downloadUrls(), (QStringList{QStringLiteral("https://git.gtahub.st/TrustNo1/Darner") + release}));
    QCOMPARE(dn->sourceLabel(), QStringLiteral("community mirror: TrustNo1/Darner"));
    // a repository on a forge: the update check asks it, so a newer Darner is offered (without a repo it never was)
    QCOMPARE(RunnerUpdate::apiBase(*dn), QUrl(QStringLiteral("https://git.gtahub.st/api/v1")));

    // its command line, as its author's launchers start it: run, the game, --execute and the game's console
    const QString game = QStringLiteral("C:/Games/My Dump/game_scarlett_master.exe");
    const auto tokens = dn->tokens(QStringLiteral("C:/Games/My Dump"), game, QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const QStringList start{QStringLiteral("run"), QDir::toNativeSeparators(game), QStringLiteral("--execute"), QStringLiteral("--console")};
    QCOMPARE(dn->runArguments(tokens, {}, {}), start + QStringList{QStringLiteral("series-s")});
    const auto anaconda = dn->tokens(QStringLiteral("C:/Games/My Dump"), game, QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    QCOMPARE(dn->runArguments(anaconda, {}, {}), start + QStringList{QStringLiteral("series-x")});

    // its environment: DARNER_* only, its folders in its runner folder, NVIDIA's and AMD's fetched files
    // named, MFG unlocker, add-on claims, the offline store and the update check off whatever the
    // launcher's own environment says, and stray names that would move its folders or load a DLL kept out
    qputenv("DARNER_DLC_OWNED", "all");
    qputenv("DARNER_OFFLINE_STORE", "1");
    qputenv("DARNER_MFG_UNLOCKER", "1");
    qputenv("DARNER_MFG_UNLOCKER_DLL", "C:/elsewhere/winmm.dll");
    qputenv("DARNER_HOME_PICKED", "1");
    qputenv("DARNER_PIPELINE_CACHE_DIR", "C:/elsewhere/pipelines");
    const QProcessEnvironment env = dn->processEnvironment(tokens, {}, false);
    for (const char* name : {"DARNER_DLC_OWNED", "DARNER_OFFLINE_STORE", "DARNER_MFG_UNLOCKER", "DARNER_MFG_UNLOCKER_DLL", "DARNER_HOME_PICKED", "DARNER_PIPELINE_CACHE_DIR"})
        qunsetenv(name);
    const QString runnerDir = QDir::toNativeSeparators(Paths::runnerDir(dn->id));
    QCOMPARE(env.value(QStringLiteral("DARNER_HOME")), runnerDir);
    QCOMPARE(QDir::fromNativeSeparators(env.value(QStringLiteral("DARNER_CACHE_DIR"))), QDir::fromNativeSeparators(runnerDir) + QStringLiteral("/cache-next"));
    QCOMPARE(QDir::fromNativeSeparators(env.value(QStringLiteral("DARNER_DATA_DIR"))), QDir::fromNativeSeparators(runnerDir) + QStringLiteral("/data"));
    QVERIFY(QDir::fromNativeSeparators(env.value(QStringLiteral("DARNER_GAME_DIR"))).endsWith(QStringLiteral("Games/My Dump")));
    const auto inInstall = [dn](const QString& path) { return QDir::toNativeSeparators(QDir(dn->installDir()).filePath(path)); };
    const auto native = [](QString value) { return QDir::toNativeSeparators(value.replace(QLatin1Char('\\'), QLatin1Char('/'))); };
    QCOMPARE(native(env.value(QStringLiteral("DARNER_DLSS_PATH"))), inInstall(QStringLiteral("dlss")));
    QCOMPARE(native(env.value(QStringLiteral("DARNER_STREAMLINE_DIR"))), inInstall(QStringLiteral("dlss")));
    QCOMPARE(native(env.value(QStringLiteral("DARNER_FSR_PATH"))), inInstall(QStringLiteral("fsr")));
    for (const char* name : {"DARNER_DLC_OWNED", "DARNER_OFFLINE_STORE", "DARNER_MFG_UNLOCKER", "DARNER_FORCE_MFG_RTX40", "DARNER_UPDATE_CHECK"})
        QVERIFY2(env.value(QLatin1String(name)) == QStringLiteral("0"), name);
    QVERIFY(!env.contains(QStringLiteral("DARNER_MFG_UNLOCKER_DLL")));
    QVERIFY(!env.contains(QStringLiteral("DARNER_HOME_PICKED")));
    QVERIFY(!env.contains(QStringLiteral("DARNER_PIPELINE_CACHE_DIR")));
    for (const auto& [name, value] : dn->environment)
        QVERIFY2(name.startsWith(QLatin1String("DARNER_")), qPrintable(name));
    for (const RunnerSpec::Option& o : dn->options) {
        for (const auto& [name, value] : o.environment)
            QVERIFY2(name != QLatin1String("DARNER_DLC_OWNED") && name != QLatin1String("DARNER_OFFLINE_STORE"), qPrintable(o.key));
    }
    for (const RunnerSpec::Setting& s : dn->settings)
        QVERIFY2(s.variable != QLatin1String("DARNER_DLC_OWNED") && s.variable != QLatin1String("DARNER_OFFLINE_STORE"), qPrintable(s.key));

    // the pre-cache is its preload of the game, with the game's settings
    QVERIFY(dn->supportsPrecache());
    QCOMPARE(dn->precache.size(), 1);
    QCOMPARE(dn->precache.first().args, (QStringList{QStringLiteral("preload"), QStringLiteral("{gameExe}")}));
    QCOMPARE(dn->precache.first().parser, QStringLiteral("darner-preload"));
    QVERIFY(dn->precache.first().needs.isEmpty());
    QVERIFY2(dn->precache.first().label.isEmpty(), "the parser names each phase of the preload");

    resetLocations();
    RunnerManager m;
    QCOMPARE(m.status(dn->id).state, RunnerManager::State::NotInstalled);
    QVERIFY(m.isInstallable(dn->id));
}

// A runner the catalog marks replacedBy another (a fixture entry here, replaced by Darner) installs no
// more: the replacement does. A failed download of it leaves no Try again, and a copy installed before
// keeps running as it is, with no update or repair offered and nothing deleted.
void TestRunners::aReplacedRunnerInstallsNoMore()
{
    const RunnerSpec* dn = Runners::find(QStringLiteral("darner"));
    const RunnerSpec* replaced = Runners::find(QStringLiteral("fixture-replaced"));
    QVERIFY(dn && replaced);
    QCOMPARE(replaced->replacedBy, dn->id);
    QVERIFY(replaced->isPinned());

    resetLocations();
    RunnerManager m;
    QCOMPARE(m.status(replaced->id).state, RunnerManager::State::Unavailable);
    QVERIFY(!m.isInstallable(replaced->id));
    QString error;
    QVERIFY(!m.install(replaced->id, &error));
    QVERIFY2(error.contains(QStringLiteral("Darner replaces it")), qPrintable(error));
    QVERIFY(!QFileInfo::exists(replaced->installDir()));

    // a download of it that failed before (say its repository answered 451) leaves no Try again behind
    QVERIFY(QDir().mkpath(replaced->dataDir()));
    {
        QFile failed(RunnerInstall::failurePath(replaced->id));
        QVERIFY(failed.open(QIODevice::WriteOnly));
        failed.write(QJsonDocument(QJsonObject{{QStringLiteral("error"), QStringLiteral("HTTP 451")}}).toJson());
    }
    QCOMPARE(m.status(replaced->id).state, RunnerManager::State::Unavailable);
    QVERIFY(m.status(replaced->id).error.isEmpty());
    QVERIFY(QFile::remove(RunnerInstall::failurePath(replaced->id)));

    // a copy installed before keeps running as it is: no update, no repair offered, nothing deleted
    const QString exe = QDir(replaced->installDir()).filePath(replaced->executable);
    QVERIFY(QDir().mkpath(QFileInfo(exe).absolutePath()));
    {
        QFile program(exe);
        QVERIFY(program.open(QIODevice::WriteOnly));
        program.write("fixture");
        QFile rec(QDir(replaced->dataDir()).filePath(QStringLiteral("runner.json")));
        QVERIFY(rec.open(QIODevice::WriteOnly | QIODevice::Truncate));
        rec.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), replaced->id}, {QStringLiteral("version"), QStringLiteral("v2026.11.29.01")},
                                            {QStringLiteral("executable"), replaced->executable}})
                      .toJson());
    }
    const RunnerManager::Status kept = m.status(replaced->id);
    QCOMPARE(kept.state, RunnerManager::State::Installed);
    QVERIFY(kept.updateVersion.isEmpty());
    QVERIFY(m.isRunnable(replaced->id));
    QVERIFY(m.isInstallable(replaced->id));
    QVERIFY(QFileInfo::exists(exe));
    QVERIFY(QDir(replaced->dataDir()).removeRecursively());
}

// A runner the catalog withdraws (larp (AMD): its repository was taken down) installs, updates and repairs
// no more, with the catalog's reason, and passes out of the recommendation; a copy installed before keeps
// running as it is, even one that lacks a file the catalog fetches into it, and nothing is deleted.
void TestRunners::aWithdrawnRunnerInstallsNoMoreButKeepsPlaying()
{
    const RunnerSpec* withdrawn = Runners::find(QStringLiteral("larp-amd"));
    QVERIFY(withdrawn);
    QVERIFY(!withdrawn->withdrawn.isEmpty());
    QVERIFY(withdrawn->replacedBy.isEmpty());
    QVERIFY(withdrawn->isPinned());
    QVERIFY(!withdrawn->fetches.isEmpty());

    resetLocations();
    RunnerManager m;
    QCOMPARE(m.status(withdrawn->id).state, RunnerManager::State::Unavailable);
    QVERIFY(!m.isInstallable(withdrawn->id));
    QString error;
    QVERIFY(!m.install(withdrawn->id, &error));
    QCOMPARE(error, withdrawn->retiredReason());
    QVERIFY2(error.contains(withdrawn->withdrawn), qPrintable(error));
    QVERIFY(!QFileInfo::exists(withdrawn->installDir()));
    auto installable = [&m](const QString& id) { return m.isInstallable(id); };
    QVERIFY(Runners::recommend(Runners::kVendorAmd, QStringLiteral("Radeon RX 6800 XT"), 16 * kGb, 32 * kGb, installable).runnerId != withdrawn->id);

    // a copy installed before keeps running, with no update or repair offered for the files it lacks
    const QString exe = QDir(withdrawn->installDir()).filePath(withdrawn->executable);
    QVERIFY(QDir().mkpath(QFileInfo(exe).absolutePath()));
    {
        QFile program(exe);
        QVERIFY(program.open(QIODevice::WriteOnly));
        program.write("installed");
        QFile rec(QDir(withdrawn->dataDir()).filePath(QStringLiteral("runner.json")));
        QVERIFY(rec.open(QIODevice::WriteOnly | QIODevice::Truncate));
        rec.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), withdrawn->id}, {QStringLiteral("version"), withdrawn->releaseTag},
                                            {QStringLiteral("executable"), withdrawn->executable}})
                      .toJson());
    }
    const RunnerManager::Status kept = m.status(withdrawn->id);
    QCOMPARE(kept.state, RunnerManager::State::Installed);
    QVERIFY(kept.updateVersion.isEmpty());
    QVERIFY(kept.repairVersion.isEmpty());
    QVERIFY(m.isRunnable(withdrawn->id));
    QVERIFY(!m.install(withdrawn->id, &error));
    QVERIFY(QFileInfo::exists(exe));
    QVERIFY(QDir(withdrawn->dataDir()).removeRecursively());
}

// A variable an option or a setting sets is the launcher's to choose: with the option off, or the setting
// at its default, one in the launcher's own environment does not reach the runner.
void TestRunners::optionAndSettingVariablesAreNeverInherited()
{
    RunnerSpec spec;
    spec.id = QStringLiteral("inherit-test");
    spec.environment = {{QStringLiteral("XSEMU_TEST_FIXED"), QStringLiteral("fixed")}};
    spec.options = {{QStringLiteral("rt"), QStringLiteral("Ray tracing"), QStringLiteral("t"), false, {{QStringLiteral("XSEMU_TEST_RT"), QStringLiteral("1")}}, {}, {}}};
    spec.settings = {{QStringLiteral("scale"), QStringLiteral("Scale"), QStringLiteral("t"), {QStringLiteral("Default"), QStringLiteral("Half")},
                      {QString(), QStringLiteral("0.5")}, QStringLiteral("XSEMU_TEST_SCALE"), {}}};
    qputenv("XSEMU_TEST_RT", "1");
    qputenv("XSEMU_TEST_SCALE", "0.75");
    qputenv("XSEMU_TEST_OTHER", "kept");
    const QProcessEnvironment off = spec.processEnvironment({}, {}, false);
    const QProcessEnvironment on = spec.processEnvironment({}, {{QStringLiteral("rt"), true}}, false, {{QStringLiteral("scale"), QStringLiteral("0.5")}});
    qunsetenv("XSEMU_TEST_RT");
    qunsetenv("XSEMU_TEST_SCALE");
    qunsetenv("XSEMU_TEST_OTHER");
    QVERIFY(!off.contains(QStringLiteral("XSEMU_TEST_RT")));
    QVERIFY(!off.contains(QStringLiteral("XSEMU_TEST_SCALE")));
    QCOMPARE(off.value(QStringLiteral("XSEMU_TEST_OTHER")), QStringLiteral("kept"));
    QCOMPARE(off.value(QStringLiteral("XSEMU_TEST_FIXED")), QStringLiteral("fixed"));
    QCOMPARE(on.value(QStringLiteral("XSEMU_TEST_RT")), QStringLiteral("1"));
    QCOMPARE(on.value(QStringLiteral("XSEMU_TEST_SCALE")), QStringLiteral("0.5"));
}

// VIctory-SandBar: installed from its GitHub release (the zip whose SHA-256 its .sha256 publishes),
// started with `victory play`, its home in its own runner folder, MFG Unlocker off.
void TestRunners::sandbarRunner()
{
    const RunnerSpec* sb = Runners::find(QStringLiteral("sandbar"));
    QVERIFY(sb);
    QCOMPARE(sb->name, QStringLiteral("SandBar"));
    QCOMPARE(sb->repo, QStringLiteral("SandBar-developer/VIctory-SandBar"));
    QCOMPARE(sb->licence, QStringLiteral("GPL-3.0-or-later"));
    QCOMPARE(sb->install, RunnerSpec::Install::ReleaseAsset);
    QVERIFY(sb->isPinned());
    // the pin moves with each release (pin_runners.py), so only its shape is checked: a vX.Y.Z tag, the
    // zip named for that version and a commit, its SHA-256, and the release's download URL
    const QRegularExpressionMatch tag = QRegularExpression(QStringLiteral("^v(\\d+\\.\\d+\\.\\d+)$")).match(sb->pinnedVersion());
    QVERIFY2(tag.hasMatch(), qPrintable(sb->pinnedVersion()));
    QVERIFY2(QRegularExpression(QStringLiteral("^VIctory-SandBar-%1-[0-9a-f]{8}\\.zip$").arg(QRegularExpression::escape(tag.captured(1)))).match(sb->assetName).hasMatch(),
             qPrintable(sb->assetName));
    QVERIFY(QRegularExpression(QStringLiteral("^[0-9a-f]{64}$")).match(sb->assetSha256).hasMatch());
    QCOMPARE(sb->downloadUrl(), QStringLiteral("https://github.com/SandBar-developer/VIctory-SandBar/releases/download/%1/%2").arg(sb->pinnedVersion(), sb->assetName));
    QCOMPARE(sb->executable, QStringLiteral("victory.exe"));
    QCOMPARE(sb->recommendFor, RunnerSpec::Vendor::Nvidia);
    QVERIFY(sb->recommendNeedsGpuUploadHeaps);
    QVERIFY(sb->disclaimer.contains(QStringLiteral("Windows 11 24H2 (build 26100)")));
    QVERIFY(sb->disclaimer.contains(QStringLiteral("RTX 20 and GTX 16")));
    QVERIFY(sb->replacedBy.isEmpty());
    // ahead of Darner in the list, which stays installable and selectable
    const QList<RunnerSpec>& list = Runners::curated();
    const auto at = [&list](const char* id) {
        return std::find_if(list.begin(), list.end(), [id](const RunnerSpec& r) { return r.id == QLatin1String(id); }) - list.begin();
    };
    QVERIFY(at("sandbar") < at("darner"));
    QVERIFY(Runners::find(QStringLiteral("darner"))->replacedBy.isEmpty());

    const QString gameExe = QStringLiteral("C:/g/game_scarlett_master.exe");
    const auto seriesS = sb->tokens(QStringLiteral("C:/g"), gameExe, QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const QStringList mfgOff = {QStringLiteral("--set"), QStringLiteral("VICTORY_MFG_UNLOCKER=0"), QStringLiteral("--set"), QStringLiteral("VICTORY_FORCE_MFG_RTX40=0")};
    QCOMPARE(sb->runArguments(seriesS, {}, {}), QStringList({QStringLiteral("play"), QDir::toNativeSeparators(gameExe), QStringLiteral("--series-s")}) + mfgOff);
    const auto seriesX = sb->tokens(QStringLiteral("C:/g"), gameExe, QStringLiteral("T"), QStringLiteral("anaconda"), 0);
    QCOMPARE(sb->runArguments(seriesX, {}, {}), QStringList({QStringLiteral("play"), QDir::toNativeSeparators(gameExe)}) + mfgOff);

    // its home is the runner folder; a launcher-wide cache folder or config never reaches it
    qputenv("VICTORY_CACHE_DIR", "D:/elsewhere");
    qputenv("VICTORY_CONFIG", "D:/elsewhere/victory.toml");
    const QProcessEnvironment env = sb->processEnvironment(seriesS, {}, false);
    qunsetenv("VICTORY_CACHE_DIR");
    qunsetenv("VICTORY_CONFIG");
    QCOMPARE(QDir::fromNativeSeparators(env.value(QStringLiteral("VICTORY_HOME"))), sb->dataDir());
    QVERIFY(QDir::fromNativeSeparators(env.value(QStringLiteral("VICTORY_GAME_DIR"))).endsWith(QStringLiteral(":/g")));
    QCOMPARE(QDir::fromNativeSeparators(env.value(QStringLiteral("VICTORY_DATA_DIR"))), sb->dataDir() + QStringLiteral("/data"));
    QVERIFY(!env.contains(QStringLiteral("VICTORY_CACHE_DIR")));
    QVERIFY(!env.contains(QStringLiteral("VICTORY_CONFIG")));
    QCOMPARE(sb->resolvedCacheDir(), sb->dataDir() + QStringLiteral("/cache"));

    // the pre-cache is its preload, read with Darner's parser (the same lines)
    QVERIFY(sb->supportsPrecache());
    QCOMPARE(sb->precache.size(), 1);
    QCOMPARE(sb->precache.first().args, QStringList{QStringLiteral("preload")});
    QCOMPARE(sb->precache.first().parser, QStringLiteral("darner-preload"));
    QCOMPARE(sb->precacheMethod, QStringLiteral("victory.exe preload"));
}

// Every switch and per-game choice on a `play` runner's card (SandBar) reaches its run as a
// --set, which wins over what its F1 menu saved; at the runner's default a switch passes nothing, so the
// F1 menu rules. switches: key and the --set its other side passes; settings: key, value and its --set.
static void menuChoicesReachRuns(const QString& id, const QList<QPair<QString, QString>>& switches, const QList<std::tuple<QString, QString, QString>>& settings)
{
    const RunnerSpec* r = Runners::find(id);
    QVERIFY(r);
    const QString gameExe = QStringLiteral("C:/g/game_scarlett_master.exe");
    const auto tokens = r->tokens(QStringLiteral("C:/g"), gameExe, QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const QStringList base = r->runArguments(tokens, {}, {});
    const auto extra = [&](const QHash<QString, bool>& choices, const QVariantMap& overrides) { return r->runArguments(tokens, choices, overrides).mid(base.size()); };
    const auto set = [](const QString& nameValue) { return QStringList{QStringLiteral("--set"), nameValue}; };

    QCOMPARE(r->options.size(), switches.size());
    for (const auto& [key, nameValue] : switches) {
        const auto option = std::find_if(r->options.begin(), r->options.end(), [&key](const RunnerSpec::Option& o) { return o.key == key; });
        QVERIFY2(option != r->options.end(), qPrintable(key));
        QVERIFY2(!option->description.isEmpty() && option->environment.isEmpty(), qPrintable(key)); // `play` clears its environment
        QVERIFY2(extra({{key, option->on}}, {}).isEmpty(), qPrintable(key));
        QCOMPARE(extra({{key, !option->on}}, {}), set(nameValue));
    }
    QCOMPARE(r->settings.size(), settings.size());
    for (const RunnerSpec::Setting& setting : r->settings) {
        QCOMPARE(setting.values.first(), QString());
        QCOMPARE(setting.labels.size(), setting.values.size());
        QVERIFY(!setting.description.isEmpty() && setting.variable.isEmpty());
        for (const QString& value : setting.values.mid(1))
            QVERIFY2(!value.isEmpty(), qPrintable(setting.key)); // an empty --set reads as on for some of its switches
    }
    for (const auto& [key, value, nameValue] : settings) {
        QVERIFY2(extra({}, {{key, value}}) == set(nameValue), qPrintable(key));
        // nothing reaches the environment: `play` would clear it
        QVERIFY(r->settingEnvironment({{key, value}}).isEmpty());
    }
    // a value the runner does not declare is ignored
    QVERIFY(extra({}, {{QStringLiteral("vram"), QStringLiteral("999999")}}).isEmpty());
}

void TestRunners::sandbarSettingsReachItsRuns()
{
    const QList<QPair<QString, QString>> switches = {{QStringLiteral("fullscreen"), QStringLiteral("VICTORY_FULLSCREEN=1")},
                                                     {QStringLiteral("fpsLine"), QStringLiteral("VICTORY_FPS_LINE=0")},
                                                     {QStringLiteral("reflections"), QStringLiteral("VICTORY_AMBIENT_SPECULAR=1")},
                                                     {QStringLiteral("mouseKeyboard"), QStringLiteral("VICTORY_MNK=1")},
                                                     {QStringLiteral("mouseCapture"), QStringLiteral("VICTORY_MOUSE_CAPTURE=1")},
                                                     {QStringLiteral("englishKeys"), QStringLiteral("VICTORY_IME_ENGLISH=1")}};
    const QList<std::tuple<QString, QString, QString>> settings = {
        {QStringLiteral("fps"), QStringLiteral("16667"), QStringLiteral("VICTORY_FRAME_INTERVAL_US=16667")},
        {QStringLiteral("vram"), QStringLiteral("8192"), QStringLiteral("VICTORY_VRAM_BUDGET_MB=8192")},
        {QStringLiteral("dlssPreset"), QStringLiteral("auto"), QStringLiteral("VICTORY_DLSS_PRESET=auto")},
        {QStringLiteral("ambient"), QStringLiteral("0"), QStringLiteral("VICTORY_AMBIENT=0")},
        {QStringLiteral("fog"), QStringLiteral("1.5"), QStringLiteral("VICTORY_AMBIENT_AIR=1.5")},
        {QStringLiteral("shadowLift"), QStringLiteral("0.15"), QStringLiteral("VICTORY_SHADOW_LIFT=0.15")},
        {QStringLiteral("leaveOut"), QStringLiteral("731a39171b568298"), QStringLiteral("VICTORY_LEAVE_OUT=731a39171b568298")},
        {QStringLiteral("controls"), QStringLiteral("gamepad"), QStringLiteral("VICTORY_CONTROLS=gamepad")}};
    menuChoicesReachRuns(QStringLiteral("sandbar"), switches, settings);
    const RunnerSpec* sb = Runners::find(QStringLiteral("sandbar"));
    QVERIFY(std::find_if(sb->options.begin(), sb->options.end(), [](const RunnerSpec::Option& o) { return o.key == QLatin1String("fpsLine"); })->on);
}

// Darner's F1 menu rows on its card and Game details, delivered the same way
// Darner's new base reads no --set: every switch and per-game choice on its card reaches its run as a
// variable, which wins over what its F1 menu saved; at the runner's default a switch sets nothing, so
// the F1 menu rules, and the command line stays the same.
void TestRunners::darnerSettingsReachItsRuns()
{
    const QList<QPair<QString, QString>> switches = {{QStringLiteral("fullscreen"), QStringLiteral("DARNER_DISPLAY_MODE=borderless")},
                                                     {QStringLiteral("hideFpsLine"), QStringLiteral("DARNER_FPS_LINE=0")},
                                                     {QStringLiteral("reflections"), QStringLiteral("DARNER_AMBIENT_SPECULAR=1")},
                                                     {QStringLiteral("mouseKeyboard"), QStringLiteral("DARNER_MNK=1")},
                                                     {QStringLiteral("freeCursor"), QStringLiteral("DARNER_MOUSE_CAPTURE=0")},
                                                     {QStringLiteral("englishKeys"), QStringLiteral("DARNER_IME_ENGLISH=1")},
                                                     {QStringLiteral("vehicleCenter"), QStringLiteral("DARNER_VEHICLE_AUTO_CENTER=1")}};
    const QList<std::tuple<QString, QString, QString>> settings = {
        {QStringLiteral("frameRate"), QStringLiteral("60"), QStringLiteral("DARNER_FRAME_RATE=60")},
        {QStringLiteral("textureQuality"), QStringLiteral("half"), QStringLiteral("DARNER_TEXTURE_QUALITY=half")},
        {QStringLiteral("vram"), QStringLiteral("8192"), QStringLiteral("DARNER_VRAM_BUDGET_MB=8192")},
        {QStringLiteral("dlssPreset"), QStringLiteral("k"), QStringLiteral("DARNER_DLSS_PRESET=k")},
        {QStringLiteral("sharpening"), QStringLiteral("0.35"), QStringLiteral("DARNER_SHARPENING=0.35")},
        {QStringLiteral("ambient"), QStringLiteral("0"), QStringLiteral("DARNER_AMBIENT=0")},
        {QStringLiteral("fog"), QStringLiteral("1.5"), QStringLiteral("DARNER_AMBIENT_AIR=1.5")},
        {QStringLiteral("shadowLift"), QStringLiteral("0.15"), QStringLiteral("DARNER_SHADOW_LIFT=0.15")},
        {QStringLiteral("controls"), QStringLiteral("dualsense"), QStringLiteral("DARNER_CONTROLS=dualsense")}};

    const RunnerSpec* r = Runners::find(QStringLiteral("darner"));
    QVERIFY(r);
    const auto tokens = r->tokens(QStringLiteral("C:/g"), QStringLiteral("C:/g/game_scarlett_master.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
    const QStringList base = r->runArguments(tokens, {}, {});
    const auto variables = [&](const QHash<QString, bool>& choices, const QVariantMap& overrides) {
        const QProcessEnvironment env = r->processEnvironment(tokens, choices, false, overrides);
        const QProcessEnvironment plain = r->processEnvironment(tokens, {}, false);
        QStringList added;
        for (const QString& name : env.keys())
            if (!plain.contains(name) || plain.value(name) != env.value(name))
                added << name + QLatin1Char('=') + env.value(name);
        return added;
    };

    QCOMPARE(r->options.size(), switches.size());
    for (const auto& [key, nameValue] : switches) {
        const auto option = std::find_if(r->options.begin(), r->options.end(), [&key](const RunnerSpec::Option& o) { return o.key == key; });
        QVERIFY2(option != r->options.end(), qPrintable(key));
        QVERIFY2(!option->description.isEmpty() && !option->on && option->arguments.isEmpty() && option->offArguments.isEmpty(), qPrintable(key));
        QVERIFY2(variables({{key, false}}, {}).isEmpty(), qPrintable(key));
        QCOMPARE(variables({{key, true}}, {}), QStringList{nameValue});
        QCOMPARE(r->runArguments(tokens, {{key, true}}, {}), base);
    }
    QCOMPARE(r->settings.size(), settings.size());
    for (const RunnerSpec::Setting& setting : r->settings) {
        QCOMPARE(setting.values.first(), QString());
        QCOMPARE(setting.labels.size(), setting.values.size());
        QVERIFY(!setting.description.isEmpty() && setting.variable.startsWith(QLatin1String("DARNER_")) && setting.arguments.isEmpty());
    }
    for (const auto& [key, value, nameValue] : settings) {
        QCOMPARE(variables({}, {{key, value}}), QStringList{nameValue});
        QCOMPARE(r->runArguments(tokens, {}, {{key, value}}), base);
    }
    // a value the runner does not declare is ignored
    QVERIFY(variables({}, {{QStringLiteral("vram"), QStringLiteral("999999")}}).isEmpty());
}

// Direct3D 12 GPU upload heaps: what Direct3D 12 answered decides; without an answer, the Windows build
// and the card's name do.
void TestRunners::sandbarUploadHeapDetection()
{
    using H = GpuUploadHeaps;
    const quint32 nv = Runners::kVendorNvidia;
    const QString rtx4080 = QStringLiteral("NVIDIA GeForce RTX 4080");
    // the runtime's answer wins over everything else
    QVERIFY(Runners::gpuUploadHeapsProblem(26100, nv, rtx4080, H::Supported).isEmpty());
    QVERIFY(Runners::gpuUploadHeapsProblem(26200, nv, rtx4080, H::Unsupported).contains(QStringLiteral("resizable BAR")));
    // no answer: build 26100 and up, and a GeForce RTX 30 or newer
    QVERIFY(Runners::gpuUploadHeapsProblem(26100, nv, rtx4080, H::Unknown).isEmpty());
    QVERIFY(Runners::gpuUploadHeapsProblem(26200, nv, QStringLiteral("NVIDIA GeForce RTX 3060 Laptop GPU"), H::Unknown).isEmpty());
    QVERIFY(Runners::gpuUploadHeapsProblem(26100, nv, QStringLiteral("NVIDIA GeForce RTX 5090"), H::Unknown).isEmpty());
    for (int build : {22631, 19045}) {
        const QString why = Runners::gpuUploadHeapsProblem(build, nv, rtx4080, H::Unknown);
        QVERIFY2(why.contains(QString::number(build)) && why.contains(QStringLiteral("26100")), qPrintable(why));
    }
    QVERIFY(Runners::gpuUploadHeapsProblem(0, nv, rtx4080, H::Unknown).contains(QStringLiteral("could not be read")));
    for (const char* turing : {"NVIDIA GeForce RTX 2080 Ti", "NVIDIA GeForce RTX 2060 SUPER", "NVIDIA GeForce GTX 1660 Ti", "NVIDIA GeForce GTX 1650", "NVIDIA TITAN RTX",
                               "Quadro RTX 5000"}) {
        const QString why = Runners::gpuUploadHeapsProblem(26100, nv, QLatin1String(turing), H::Unknown);
        QVERIFY2(why.contains(QStringLiteral("RTX 20 or GTX 16")), turing);
    }
    for (const char* older : {"NVIDIA GeForce GTX 1080", "NVIDIA GeForce GTX 970"})
        QVERIFY2(Runners::gpuUploadHeapsProblem(26100, nv, QLatin1String(older), H::Unknown).contains(QStringLiteral("RTX 30 or newer")), older);
    QVERIFY(!Runners::gpuUploadHeapsProblem(26100, Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 7900 XTX"), H::Unknown).isEmpty());
}

// SandBar is the NVIDIA pick only where its memory model can work; elsewhere Darner is, and the reason
// carries SandBar's disclaimer.
void TestRunners::sandbarRecommendation()
{
    using H = GpuUploadHeaps;
    auto everything = [](const QString&) { return true; };
    auto all = [](const QString& id) { return !id.startsWith(QLatin1String("larp")); };
    const auto vram = [](int gigabytes) { return quint64(gigabytes) * kGb; };
    const QString rtx4080 = QStringLiteral("NVIDIA GeForce RTX 4080");
    const Runners::PcFeatures win11_24h2{26100, H::Unknown};

    // larp is the NVIDIA pick wherever it can be installed, then larp (GIMZZY); SandBar's rules decide
    // where neither can be
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 32 * kGb, everything, win11_24h2).runnerId, QStringLiteral("larp"));
    const auto picked = Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 32 * kGb, all, win11_24h2);
    QCOMPARE(picked.runnerId, QStringLiteral("sandbar"));
    QVERIFY(picked.reason.contains(QStringLiteral("SandBar continues the TrustNo1 NVIDIA fork")));
    QVERIFY(!picked.reason.contains(QStringLiteral("not recommended")));
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 32 * kGb, all, {26100, H::Supported}).runnerId, QStringLiteral("sandbar"));

    // The vendor pick checks mesh support independently of upload heaps.
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 32 * kGb, all, {26100, H::Supported, false}).runnerId,
             QStringLiteral("darner"));

    const RunnerSpec* sb = Runners::find(QStringLiteral("sandbar"));
    // an older Windows, an RTX 20 card, or Direct3D 12 saying no: Darner, with the disclaimer as the reason
    for (const auto& [pc, gpu] : QList<QPair<Runners::PcFeatures, QString>>{{{22631, H::Unknown}, rtx4080},
                                                                          {{19045, H::Unknown}, rtx4080},
                                                                          {win11_24h2, QStringLiteral("NVIDIA GeForce RTX 2080 SUPER")},
                                                                          {{26100, H::Unsupported}, rtx4080}}) {
        const auto rec = Runners::recommend(Runners::kVendorNvidia, gpu, vram(16), 32 * kGb, all, pc);
        QCOMPARE(rec.runnerId, QStringLiteral("darner"));
        QVERIFY2(rec.reason.contains(QStringLiteral("Darner (formerly the TrustNo1 NVIDIA fork)")), qPrintable(rec.reason));
        QVERIFY2(rec.reason.contains(QStringLiteral("SandBar is not recommended here")), qPrintable(rec.reason));
        QVERIFY2(rec.reason.contains(sb->disclaimer), qPrintable(rec.reason));
    }
    // less RAM than it asks for, or a GTX 10 card with no mesh shaders: Darner, nothing said of SandBar
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 16 * kGb, all, win11_24h2).runnerId, QStringLiteral("darner"));
    const auto gtx = Runners::recommend(Runners::kVendorNvidia, QStringLiteral("NVIDIA GeForce GTX 1080"), vram(8), 32 * kGb, all, win11_24h2);
    QCOMPARE(gtx.runnerId, QStringLiteral("darner"));
    QVERIFY(!gtx.reason.contains(QStringLiteral("SandBar")));
    // not installable here (on Linux, or not pinned): Darner
    auto withoutSandbar = [](const QString& id) { return !id.startsWith(QLatin1String("larp")) && id != QLatin1String("sandbar"); };
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, rtx4080, vram(16), 32 * kGb, withoutSandbar, win11_24h2).runnerId, QStringLiteral("darner"));
    // an AMD card never gets it
    QVERIFY(Runners::recommend(Runners::kVendorAmd, QStringLiteral("AMD Radeon RX 7900 XTX"), vram(24), 64 * kGb, all, win11_24h2).runnerId != QLatin1String("sandbar"));
}

// Its release zip holds victory.exe at the root beside its docs: it installs as it is, checked against
// the pinned SHA-256 first.
void TestRunners::sandbarInstallsFromItsZip()
{
    if (QStandardPaths::findExecutable(QStringLiteral("unzip")).isEmpty() && QStandardPaths::findExecutable(QStringLiteral("tar")).isEmpty())
        QSKIP("no unzip or tar to unpack a zip with");
    const QString tree = m_dir.filePath(QStringLiteral("sandbar-zip"));
    for (const QString& name : {QStringLiteral("victory.exe"), QStringLiteral("LICENSE"), QStringLiteral("SOURCE.txt"), QStringLiteral("Play-MyRig.cmd"),
                                QStringLiteral("docs/settings.md"), QStringLiteral("scripts/play-rig.ps1")}) {
        QVERIFY(QDir().mkpath(QFileInfo(QDir(tree).filePath(name)).absolutePath()));
        QFile f(QDir(tree).filePath(name));
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write("fixture " + name.toUtf8());
    }
    const QString zip = m_dir.filePath(Runners::find(QStringLiteral("sandbar"))->assetName);
#ifdef Q_OS_WIN
    QVERIFY(run(QStringLiteral("tar"), {QStringLiteral("-a"), QStringLiteral("-c"), QStringLiteral("-f"), zip, QStringLiteral("victory.exe"), QStringLiteral("LICENSE"),
                                      QStringLiteral("SOURCE.txt"), QStringLiteral("Play-MyRig.cmd"), QStringLiteral("docs"), QStringLiteral("scripts")}, tree));
#else
    QVERIFY(run(QStringLiteral("python3"), {QStringLiteral("-c"), QStringLiteral("import shutil,sys; shutil.make_archive(sys.argv[1][:-4], 'zip', sys.argv[2])"), zip, tree}, m_dir.path()));
#endif
    RunnerSpec spec = *Runners::find(QStringLiteral("sandbar"));
    spec.id = QStringLiteral("sandbar-fixture");
    spec.linuxBuild.support = RunnerSpec::LinuxSupport::Supported;
    spec.assetUrl = QUrl::fromLocalFile(zip).toString();
    // the fixture stands in for every home: its copy on the community mirror would serve the real release
    spec.mirrors.clear();
    {
        // the curated pin is the real release's hash: this fixture is refused, and nothing is installed
        RunnerInstall installer(spec);
        QSignalSpy done(&installer, &RunnerInstall::finished);
        installer.start();
        QVERIFY(done.count() == 1 || done.wait(30000));
        QVERIFY(!done.first().at(0).toBool());
        QVERIFY(done.first().at(1).toString().contains(QStringLiteral("pinned SHA-256")));
        QVERIFY(!QFileInfo::exists(QDir(spec.installDir()).filePath(spec.executable)));
    }
    spec.assetSha256 = sha256(zip);
    // and its program is pinned too (fileSha256): the fixture's
    spec.fileSha256 = {{QStringLiteral("victory.exe"), sha256(QDir(tree).filePath(QStringLiteral("victory.exe")))}};
    RunnerInstall installer(spec);
    QSignalSpy done(&installer, &RunnerInstall::finished);
    installer.start();
    QVERIFY(done.count() == 1 || done.wait(30000));
    QVERIFY2(done.first().at(0).toBool(), qPrintable(done.first().at(1).toString()));
    QFile exe(QDir(spec.installDir()).filePath(QStringLiteral("victory.exe")));
    QVERIFY(exe.open(QIODevice::ReadOnly));
    QCOMPARE(exe.readAll(), QByteArray("fixture victory.exe"));
    QVERIFY(QFileInfo::exists(QDir(spec.installDir()).filePath(QStringLiteral("docs/settings.md"))));
    QFile record(QDir(spec.dataDir()).filePath(QStringLiteral("runner.json")));
    QVERIFY(record.open(QIODevice::ReadOnly));
    const auto metadata = QJsonDocument::fromJson(record.readAll()).object();
    QCOMPARE(metadata.value(QStringLiteral("version")).toString(), spec.pinnedVersion());
    QCOMPARE(metadata.value(QStringLiteral("executable")).toString(), QStringLiteral("victory.exe"));
}

// VIctory-NVIDIA's F1 choices (victory-settings.txt in its runner folder) become Darner's before its
// first run, under their new names; a file Darner already has is never replaced.
// Darner's new base keeps its settings in the game's settings.ini and reads no darner-settings.txt, so it
// carries nothing over any more. The carry itself is checked on a copy of its spec that still asks for it.
void TestRunners::darnerNoLongerCarriesVictoryNvidiaSettings()
{
    QCOMPARE(RunnerSpec::renamedSettings(QStringLiteral("VICTORY_MENU_RES=1440\r\n  VICTORY_TEX_PARK=1\n# VICTORY_NOTE\nOTHER=VICTORY_X\nDARNER_A=2"),
                                         QStringLiteral("VICTORY_"), QStringLiteral("DARNER_")),
             QStringLiteral("DARNER_MENU_RES=1440\r\n  DARNER_TEX_PARK=1\n# VICTORY_NOTE\nOTHER=VICTORY_X\nDARNER_A=2"));

    resetLocations();
    const RunnerSpec* darner = Runners::find(QStringLiteral("darner"));
    QVERIFY(darner);
    QVERIFY(darner->carrySettings.isEmpty());
    RunnerSpec carrying = *darner;
    carrying.carrySettings = {{QStringLiteral("victory-nvidia"), QStringLiteral("victory-settings.txt"), QStringLiteral("darner-settings.txt"),
                               QStringLiteral("VICTORY_"), QStringLiteral("DARNER_")}};
    const RunnerSpec* dn = &carrying;
    const QString from = QDir(Paths::runnerDir(QStringLiteral("victory-nvidia"))).filePath(QStringLiteral("victory-settings.txt"));
    const QString to = QDir(dn->dataDir()).filePath(QStringLiteral("darner-settings.txt"));
    QFile::remove(to);
    const auto tokens = dn->tokens({}, {}, {}, QStringLiteral("lockhart"), 0);

    // nothing to carry: nothing written, and the run goes on
    QFile::remove(from);
    QCOMPARE(dn->writeConfig(tokens), QString());
    QVERIFY(!QFileInfo::exists(to));

    QVERIFY(QDir().mkpath(QFileInfo(from).absolutePath()));
    const QByteArray old("VICTORY_MENU_RES=1440\r\nVICTORY_MENU_DLSS=quality\r\nVICTORY_FRAMEGEN_X=2\r\n");
    {
        QFile f(from);
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write(old);
    }
    QCOMPARE(darner->writeConfig(tokens), QString());
    QVERIFY(!QFileInfo::exists(to));
    QCOMPARE(dn->writeConfig(tokens), QString());
    QFile carried(to);
    QVERIFY(carried.open(QIODevice::ReadOnly));
    QCOMPARE(carried.readAll(), QByteArray("DARNER_MENU_RES=1440\r\nDARNER_MENU_DLSS=quality\r\nDARNER_FRAMEGEN_X=2\r\n"));
    carried.close();

    // the old file stays as it was, and Darner's own file, once there, is its own
    QFile source(from);
    QVERIFY(source.open(QIODevice::ReadOnly));
    QCOMPARE(source.readAll(), old);
    source.close();
    QVERIFY(carried.open(QIODevice::WriteOnly | QIODevice::Truncate));
    carried.write("DARNER_MENU_RES=4k\r\n");
    carried.close();
    QCOMPARE(dn->writeConfig(tokens), QString());
    QVERIFY(carried.open(QIODevice::ReadOnly));
    QCOMPARE(carried.readAll(), QByteArray("DARNER_MENU_RES=4k\r\n"));
    carried.close();
    QFile::remove(from);
    QFile::remove(to);
}

void TestRunners::recommendation()
{
    auto all = [](const QString&) { return true; };
    const QString core; // nothing fits: no runner is recommended, and the reason says to pick one
    auto none = [](const QString&) { return false; };
    const auto vram = [](int gigabytes) { return quint64(gigabytes) * kGb; };
    // larp the NVIDIA pick. The AMD larps are withdrawn and recommended for no card, so an AMD card with
    // more VRAM than VIctory-LITE's window gets no pick and is told to choose one
    const auto amd = Runners::recommend(Runners::kVendorAmd, QStringLiteral("Radeon RX 6800 XT"), vram(16), 32 * kGb, all);
    QCOMPARE(amd.runnerId, core);
    QVERIFY(amd.reason.contains(QStringLiteral("No runner for AMD GPUs")));
    for (const char* id : {"larp-community", "larp-community-amd", "larp-amd"}) {
        const RunnerSpec* withdrawn = Runners::find(QLatin1String(id));
        QVERIFY2(withdrawn && withdrawn->retired() && !withdrawn->recommendedFor(RunnerSpec::Vendor::Amd)
                     && !withdrawn->recommendedFor(RunnerSpec::Vendor::Nvidia), id);
    }
    const auto geforce = Runners::recommend(Runners::kVendorNvidia, QStringLiteral("GeForce RTX 3080"), vram(10), 32 * kGb, all);
    QCOMPARE(geforce.runnerId, QStringLiteral("larp"));
    QVERIFY(geforce.reason.contains(QStringLiteral("larp's author lists an NVIDIA GPU as a requirement")));
    auto onlyLarps = [](const QString& id) { return id == QLatin1String("larp") || id == QLatin1String("larp-amd"); };
    QCOMPARE(Runners::recommend(Runners::kVendorAmd, {}, vram(16), 32 * kGb, onlyLarps).runnerId, core);
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, {}, vram(16), 32 * kGb, onlyLarps).runnerId, QStringLiteral("larp"));
    QCOMPARE(Runners::recommend(Runners::kVendorIntel, QStringLiteral("Arc A770"), vram(16), 32 * kGb, onlyLarps).runnerId, core);
    // larp (GIMZZY) comes next on NVIDIA, and where no larp can be installed, the forks after them
    auto withoutLarp = [](const QString& id) { return id != QLatin1String("larp"); };
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, {}, vram(16), 32 * kGb, withoutLarp).runnerId, QStringLiteral("larp-gimzzy"));
    auto withoutLarps = [](const QString& id) { return !id.startsWith(QLatin1String("larp")); };
    // Darner is the NVIDIA pick after the larps wherever SandBar is not (here: a card not known to run mesh shaders)
    const auto nv = Runners::recommend(Runners::kVendorNvidia, QStringLiteral("NVIDIA GPU (sample)"), vram(12), 32 * kGb, withoutLarps);
    QCOMPARE(nv.runnerId, QStringLiteral("darner"));
    QVERIFY(nv.reason.contains(QStringLiteral("Darner (formerly the TrustNo1 NVIDIA fork) is tuned for NVIDIA RTX")));
    QVERIFY(nv.reason.contains(QStringLiteral("NVIDIA GPU (sample)")));
    auto withoutDarner = [](const QString& id) { return !id.startsWith(QLatin1String("larp")) && id != QLatin1String("darner"); };
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, {}, vram(12), 32 * kGb, withoutDarner).runnerId, core);
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, {}, vram(12), 32 * kGb, none).runnerId, core);
    QCOMPARE(Runners::recommend(Runners::kVendorIntel, QStringLiteral("Arc A770"), vram(8), 32 * kGb, all).runnerId, core);
    QCOMPARE(Runners::recommend(0, {}, 0, 32 * kGb, all).runnerId, core);
    const auto blocked = Runners::recommend(Runners::kVendorAmd, QStringLiteral("Radeon"), vram(16), 64 * kGb, none);
    QCOMPARE(blocked.runnerId, core);
    QVERIFY(blocked.reason.contains(QStringLiteral("AMD")));
    QVERIFY(blocked.reason.contains(QStringLiteral("Runners page")));

    // A GPU with little VRAM is picked by that, not by its vendor: VIctory-LITE declares a 2-6 GB
    // VRAM window and 16 GB of RAM, so it wins over every vendor fork inside it, and nowhere else.
    const auto low = Runners::recommend(Runners::kVendorNvidia, QStringLiteral("GeForce GTX 1650"), vram(4), 16 * kGb, all);
    QCOMPARE(low.runnerId, QStringLiteral("victory-lite"));
    QVERIFY(low.reason.contains(QStringLiteral("Recommended for low-VRAM GPUs")));
    QVERIFY(low.reason.contains(QStringLiteral("GeForce GTX 1650")));
    QVERIFY(low.reason.contains(QStringLiteral("4 GB")));
    QVERIFY(low.reason.contains(QStringLiteral("LITE 4 GB is tuned for a 4 GB VRAM, 16 GB RAM PC")));
    QVERIFY(low.reason.contains(QStringLiteral("needs hardware mesh shaders")));
    QCOMPARE(Runners::recommend(Runners::kVendorAmd, QStringLiteral("Radeon RX 6600"), vram(6), 16 * kGb, all).runnerId, QStringLiteral("victory-lite"));
    // outside the window (more VRAM, less RAM, a card too small to run the title, none reported) the
    // vendor's own fork applies, and a runner that is not installable is not recommended
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, QStringLiteral("GeForce RTX 3060"), vram(8), 16 * kGb, all).runnerId, QStringLiteral("larp"));
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, QStringLiteral("GeForce GTX 1650"), vram(4), 8 * kGb, all).runnerId, QStringLiteral("larp"));
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, QStringLiteral("UHD Graphics 770"), vram(1), 32 * kGb, all).runnerId, QStringLiteral("larp"));
    QCOMPARE(Runners::recommend(Runners::kVendorNvidia, QStringLiteral("GeForce GTX 1650"), 0, 16 * kGb, all).runnerId, QStringLiteral("larp"));
    auto withoutLite = [](const QString& id) { return id != QLatin1String("victory-lite"); };
    QCOMPARE(Runners::recommend(Runners::kVendorAmd, QStringLiteral("Radeon RX 6500 XT"), vram(4), 16 * kGb, withoutLite).runnerId, core);
}

void TestRunners::parsers_data()
{
    QTest::addColumn<QString>("parser");
    QTest::addColumn<QString>("line");
    QTest::addColumn<qint64>("done");
    QTest::addColumn<qint64>("total");
    QTest::newRow("git") << "git" << "Receiving objects:  45% (450/1000), 1.2 MiB" << qint64(450) << qint64(1000);
    QTest::newRow("cargo bar") << "cargo" << "    Building [=====>      ] 120/300: serde" << qint64(120) << qint64(300);
    QTest::newRow("cargo step") << "cargo" << "   Compiling serde v1.0.200" << qint64(-1) << qint64(-1);
    QTest::newRow("kelvaroq check") << "kelvaroq" << "precompile-check 812\r" << qint64(0) << qint64(812);
    QTest::newRow("kelvaroq step") << "kelvaroq" << "precompile 120 812 2" << qint64(120) << qint64(812);
    QTest::newRow("victory shaders") << "victory-shaders" << "4000 shaders in the cache, 12 s" << qint64(4000) << qint64(-1);
    QTest::newRow("victory shaders done") << "victory-shaders" << "41906 shaders in the cache, 3 do not translate, 95 s" << qint64(41906) << qint64(41906);
    QTest::newRow("victory warm header") << "victory-warm" << "9000 pipelines known, 7000 made before (last run), 4 bad; 1996 to make, 16 processes" << qint64(0) << qint64(1996);
    QTest::newRow("victory warm tick") << "victory-warm" << "500 of 1996, 40 s" << qint64(500) << qint64(1996);
    QTest::newRow("dexnom tick") << "victory-dexnom" << "   12 s  2000 shaders" << qint64(2000) << qint64(-1);
    QTest::newRow("dexnom summary") << "victory-dexnom" << "warm         4210 translated, 3 refused; 812 compute pipelines, 0 refused; 0 omitted by ray-tracing mode; 7 s"
                                    << qint64(4210) << qint64(4210);
    // cool_fox, lines as apps/victory/src/translate.rs and warm.rs print them at f4b48ad
    QTest::newRow("coolfox shaders") << "coolfox-shaders" << "4000 shaders in the cache, 12 s" << qint64(4000) << qint64(-1);
    QTest::newRow("coolfox shaders done") << "coolfox-shaders" << "25985 shaders in the cache, 12 do not translate, 340 s" << qint64(25985) << qint64(25985);
    QTest::newRow("coolfox cause") << "coolfox-shaders" << "     12  wave64 lane intrinsic  (e.g. 00ff13a2c4b5d6e7)" << qint64(-1) << qint64(-1);
    QTest::newRow("coolfox warm header") << "victory-warm" << "84012 pipelines known, 0 made before (3f9a0c11d2e4b5a6), 0 bad; 2104 to make, 21 processes" << qint64(0) << qint64(2104);
    QTest::newRow("coolfox warm tick") << "victory-warm" << "1000 of 2104, 61 s" << qint64(1000) << qint64(2104);
    QTest::newRow("coolfox warm failed") << "victory-warm" << "pipeline 17 00ff13a2c4b5d6e7aa: the compiler ended the process" << qint64(-1) << qint64(-1);
    QTest::newRow("coolfox warm made") << "victory-warm"
                                       << "2101 made in 133 s (2 have no host pipeline, 1 ended their process); ms each: median 9.1, p90 30.2, p99 120.0, most 900, sum 40 s"
                                       << qint64(2101) << qint64(-1);
    // Darner's preload, lines as apps/darner/src/translate.rs and warm.rs print them at v2026.12.01.02
    QTest::newRow("darner translating") << "darner-preload" << "25000 shaders in the cache, file 812 of 2410 (33 %, 41 % of bytes), 173 s" << qint64(812) << qint64(2410);
    QTest::newRow("darner translated") << "darner-preload" << "41906 shaders in the cache, 3 do not translate, 95 s" << qint64(-1) << qint64(-1);
    QTest::newRow("darner build header") << "darner-preload"
                                         << "83559 pipelines known, 83559 to warm, named in 2.1 s (12 have no host pipeline here); 21000 made before by what is in them (marks, on RTX), 40 the same as another, 3 bad; 62500 to make, 10 processes"
                                         << qint64(0) << qint64(62500);
    QTest::newRow("darner build tick") << "darner-preload" << "3000 of 62500, 95 s" << qint64(3000) << qint64(62500);
    QTest::newRow("darner library") << "darner-preload" << "into the pipeline library: 5595 pipelines (loading and slow ones), 8 threads" << qint64(0) << qint64(5595);
    QTest::newRow("darner library tick") << "darner-preload" << "1000 of 5595 in the library, 12 s" << qint64(1000) << qint64(5595);
    QTest::newRow("darner made") << "darner-preload"
                                 << "62490 made in 1800 s (8 have no host pipeline, 2 ended their process); ms each: median 9.1, p90 30.2, p99 120.0, most 900, sum 600 s"
                                 << qint64(62490) << qint64(-1);
    // Darner's preload on its new base, lines as apps/darner/src/preload.rs prints them at v2026.12.14.08
    QTest::newRow("darner next translating") << "darner-preload" << "translating shaders: 812 of 2410, 173 s" << qint64(812) << qint64(2410);
    QTest::newRow("darner next build header") << "darner-preload"
                                              << "83559 pipelines listed, 83559 to preload (12 without a stored shader); 21000 made before (marks), 40 the same as "
                                                 "another, 3 bad; 62500 to make, 10 processes"
                                              << qint64(0) << qint64(62500);
    QTest::newRow("darner next build tick") << "darner-preload" << "making pipelines: 3000 of 62500, 95 s" << qint64(3000) << qint64(62500);
    QTest::newRow("generic") << "other" << "step 3/9" << qint64(3) << qint64(9);
}

void TestRunners::parsers()
{
    QFETCH(QString, parser);
    QFETCH(QString, line);
    QFETCH(qint64, done);
    QFETCH(qint64, total);
    const auto u = ProgressParsers::parse(parser, line);
    QVERIFY(u.has_value());
    QCOMPARE(u->done, done);
    QCOMPARE(u->total, total);
    QVERIFY(!ProgressParsers::parse(QStringLiteral("kelvaroq"), QStringLiteral("presenting to a window")).has_value());
    // cool_fox gives no total while it translates: the bar stays indeterminate, with an estimate
    QCOMPARE(ProgressParsers::parse(QStringLiteral("coolfox-shaders"), QStringLiteral("4000 shaders in the cache, 12 s"))->estimate, 25985);
    QCOMPARE(ProgressParsers::parse(QStringLiteral("coolfox-shaders"), QStringLiteral("25985 shaders in the cache, 12 do not translate, 340 s"))->estimate, -1);
    QCOMPARE(ProgressParsers::parse(QStringLiteral("coolfox-shaders"), QStringLiteral("     12  wave64 lane intrinsic  (e.g. 00ff13a2c4b5d6e7)"))->detail,
             QStringLiteral("12 do not translate: wave64 lane intrinsic"));
    QCOMPARE(ProgressParsers::parse(QStringLiteral("darner-preload"), QStringLiteral("3000 of 62500, 95 s"))->phase, QStringLiteral("Building pipelines"));
    QCOMPARE(ProgressParsers::parse(QStringLiteral("darner-preload"), QStringLiteral("1000 of 5595 in the library, 12 s"))->phase, QStringLiteral("Storing pipelines for loading"));
    QVERIFY(!ProgressParsers::parse(QStringLiteral("darner-preload"), QStringLiteral("Preloading shaders: every shader of the title is translated")).has_value());
    QCOMPARE(ProgressParsers::parse(QStringLiteral("victory-warm"), QStringLiteral("2101 made in 133 s (2 have no host pipeline, 1 ended their process); ms each: median 9.1, p90 30.2, p99 120.0, most 900, sum 40 s"))->failed, 3);
}

void TestRunners::installsStandaloneExecutable()
{
    const QString asset = m_dir.filePath(QStringLiteral("standalone.exe"));
    QFile payload(asset);
    QVERIFY(payload.open(QIODevice::WriteOnly));
    const QByteArray bytes("fixture, not a real executable");
    QCOMPARE(payload.write(bytes), bytes.size());
    payload.close();

    RunnerSpec spec = *Runners::find(QStringLiteral("darner"));
    spec.id = QStringLiteral("standalone-fixture");
    spec.runtimeFile.clear();
    spec.runtimeFetchArgs.clear();
    spec.runtimeHint.clear();
    spec.assetName = spec.executable = QStringLiteral("standalone.exe");
    spec.assetUrl = QUrl::fromLocalFile(asset).toString();
    spec.assetSha256 = QString(64, QLatin1Char('0'));
    {
        RunnerInstall installer(spec);
        QSignalSpy done(&installer, &RunnerInstall::finished);
        installer.start();
        QVERIFY(done.count() == 1 || done.wait(30000));
        QVERIFY(!done.first().at(0).toBool());
        QVERIFY(done.first().at(1).toString().contains(QStringLiteral("pinned SHA-256")));
        QVERIFY(!QFileInfo::exists(spec.installDir()));
    }
    spec.assetSha256 = sha256(asset);
    RunnerInstall installer(spec);
    QSignalSpy done(&installer, &RunnerInstall::finished);
    installer.start();
    QVERIFY(done.count() == 1 || done.wait(30000));
    QVERIFY2(done.first().at(0).toBool(), qPrintable(done.first().at(1).toString()));
    QFile installed(QDir(spec.installDir()).filePath(spec.executable));
    QVERIFY(installed.open(QIODevice::ReadOnly));
    QCOMPARE(installed.readAll(), bytes);
    QFile record(QDir(spec.dataDir()).filePath(QStringLiteral("runner.json")));
    QVERIFY(record.open(QIODevice::ReadOnly));
    const auto metadata = QJsonDocument::fromJson(record.readAll()).object();
    QCOMPARE(metadata.value(QStringLiteral("executable")).toString(), spec.executable);
    QCOMPARE(metadata.value(QStringLiteral("version")).toString(), spec.releaseTag);
}

// A runner rebuilt from source or reinstalled replaces its program folder, but the Direct3D 12 runtime
// the user placed beside the program is theirs to keep: a reinstall must not send Windows 10 users back
// to the same missing-file refusal.
// The same carry-over for a runner rebuilt into another Runners folder: the old folder is deleted in
// the background once the new copy installs, so the runtime is copied across before that happens.
void TestRunners::copyPlacedRuntimeCoversARebuildElsewhere()
{
    RunnerSpec spec = *Runners::find(QStringLiteral("darner"));
    spec.id = QStringLiteral("carry-runtime-fixture");
    spec.runtimeFile = QStringLiteral("D3D12/D3D12Core.dll");
    const QString oldDir = m_dir.filePath(QStringLiteral("carry-old"));
    const QString placed = QDir(oldDir).filePath(spec.runtimeFile);
    QVERIFY(QDir().mkpath(QFileInfo(placed).path()));
    QFile dll(placed);
    QVERIFY(dll.open(QIODevice::WriteOnly));
    dll.write("a stand-in, not Microsoft's file");
    dll.close();

    QVERIFY(QDir().mkpath(spec.installDir()));
    RunnerInstall::copyPlacedRuntime(spec, oldDir);
    const QString carried = QDir(spec.installDir()).filePath(spec.runtimeFile);
    QVERIFY(QFileInfo::exists(carried));
    QVERIFY(QFileInfo::exists(placed)); // a copy: the old program folder keeps its own for a rollback
    QVERIFY(!QFileInfo::exists(QDir(spec.installDir()).filePath(QStringLiteral("D3D12.part")))); // nothing half-copied

    // a copy that ships its own file keeps it, and the old folder stays as it was
    QVERIFY(QFile::remove(carried));
    QFile shipped(carried);
    QVERIFY(shipped.open(QIODevice::WriteOnly));
    shipped.write("the file the new build ships");
    shipped.close();
    QVERIFY(QDir().mkpath(QFileInfo(placed).path()));
    QFile old(placed);
    QVERIFY(old.open(QIODevice::WriteOnly));
    old.write("the file the old copy had");
    old.close();
    RunnerInstall::copyPlacedRuntime(spec, oldDir);
    QVERIFY(QFileInfo::exists(carried));
    QVERIFY(QFileInfo::exists(placed));
    QDir(spec.dataDir()).removeRecursively();
}

void TestRunners::ensurePlacedRuntimeRestoresFromRollbackCopy()
{
    // Warm-up and launch refuse on Windows 10 without the runtime, so the heal runs first.
    const QByteArray oldBuild = qgetenv("XSEMU_WINDOWS_BUILD");
    const auto restoreBuild = qScopeGuard([&] {
        if (oldBuild.isEmpty())
            qunsetenv("XSEMU_WINDOWS_BUILD");
        else
            qputenv("XSEMU_WINDOWS_BUILD", oldBuild);
    });
    qputenv("XSEMU_WINDOWS_BUILD", "19045");

    RunnerSpec spec = *Runners::find(QStringLiteral("darner"));
    spec.id = QStringLiteral("ensure-runtime-fixture");
    spec.runtimeFile = QStringLiteral("D3D12/D3D12Core.dll");
    const QString placed = QDir(spec.installDir()).filePath(spec.runtimeFile);
    // an update from before the carry: the installed copy lost the runtime, while the kept
    // rollback copy still has it
    const QString kept = QDir(spec.installDir() + QStringLiteral(".old")).filePath(spec.runtimeFile);
    QVERIFY(QDir().mkpath(QFileInfo(kept).path()));
    QFile dll(kept);
    QVERIFY(dll.open(QIODevice::WriteOnly));
    dll.write("a stand-in, not Microsoft's file");
    dll.close();
    QVERIFY(QDir().mkpath(spec.installDir()));
    QVERIFY(!QFileInfo::exists(placed));

    QVERIFY(RunnerInstall::ensurePlacedRuntime(spec));
    QVERIFY(QFileInfo::exists(placed));
    QVERIFY(QFileInfo::exists(kept)); // the kept copy stays for a rollback

    // already in place: nothing to do; nowhere to copy from: false
    QVERIFY(RunnerInstall::ensurePlacedRuntime(spec));
    QVERIFY(QFile::remove(placed));
    QDir(spec.installDir() + QStringLiteral(".old")).removeRecursively();
    QVERIFY(!RunnerInstall::ensurePlacedRuntime(spec));
    QDir(spec.dataDir()).removeRecursively();
}

void TestRunners::reinstallKeepsPlacedRuntime()
{
    const QString asset = m_dir.filePath(QStringLiteral("keep-runtime.exe"));
    QFile payload(asset);
    QVERIFY(payload.open(QIODevice::WriteOnly));
    QCOMPARE(payload.write("fixture, not a real executable"), 30);
    payload.close();

    RunnerSpec spec = *Runners::find(QStringLiteral("darner"));
    spec.id = QStringLiteral("keep-runtime-fixture");
    spec.assetName = spec.executable = QStringLiteral("keep-runtime.exe");
    spec.assetUrl = QUrl::fromLocalFile(asset).toString();
    spec.assetSha256 = sha256(asset);
    spec.runtimeFile = QStringLiteral("D3D12/D3D12Core.dll");
    spec.runtimeFetchArgs.clear();

    const QString placed = QDir(spec.installDir()).filePath(spec.runtimeFile);
    for (int pass = 0; pass < 2; ++pass) {
        RunnerInstall installer(spec);
        QSignalSpy done(&installer, &RunnerInstall::finished);
        installer.start();
        QVERIFY(done.count() == 1 || done.wait(30000));
        QVERIFY2(done.first().at(0).toBool(), qPrintable(done.first().at(1).toString()));
        if (pass == 0) {
            QVERIFY(QDir().mkpath(QFileInfo(placed).path()));
            QFile dll(placed);
            QVERIFY(dll.open(QIODevice::WriteOnly));
            dll.write("a stand-in, not Microsoft's file");
            dll.close();
        }
    }
    QVERIFY(QFileInfo::exists(placed));
    QVERIFY(QFileInfo::exists(QDir(spec.installDir()).filePath(spec.executable)));
    // the replaced copy is kept for a rollback, with a copy of the runtime too
    QVERIFY(QFileInfo::exists(QDir(spec.installDir() + QStringLiteral(".old")).filePath(spec.runtimeFile)));
}

#ifdef Q_OS_LINUX
void TestRunners::rejectsDownloadWriteFailure()
{
    const QString asset = m_dir.filePath(QStringLiteral("write-failure.zip"));
    QFile payload(asset);
    QVERIFY(payload.open(QIODevice::WriteOnly));
    QCOMPARE(payload.write("fixture"), 7);
    payload.close();

    RunnerSpec spec = *Runners::find(QStringLiteral("larp"));
    spec.id = QStringLiteral("write-failure-fixture");
    spec.assetName = QStringLiteral("write-failure.zip");
    spec.assetUrl = QUrl::fromLocalFile(asset).toString();
    spec.assetSha256 = sha256(asset);
    const QDir downloads(QDir(Paths::runnerDir(spec.id)).filePath(QStringLiteral("download")));
    QVERIFY(QDir().mkpath(downloads.path()));
    QVERIFY(QFile::link(QStringLiteral("/dev/full"), downloads.filePath(spec.assetName + QStringLiteral(".part"))));

    RunnerInstall installer(spec);
    QSignalSpy done(&installer, &RunnerInstall::finished);
    installer.start();
    QVERIFY(done.count() == 1 || done.wait(30000));
    QVERIFY(!done.first().at(0).toBool());
    QVERIFY(done.first().at(1).toString().startsWith(QStringLiteral("Cannot write")));
    QVERIFY(!downloads.exists(spec.assetName));
    QVERIFY(!QFileInfo::exists(spec.installDir()));
}
#endif

void TestRunners::installsReleaseAsset()
{
    if (!QFileInfo::exists(m_zip))
        QSKIP("no zip tool on this machine");
    RunnerManager m;
    const QString id = QStringLiteral("fixture-release");
    QCOMPARE(m.status(id).state, RunnerManager::State::NotInstalled);
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QString error;
    QVERIFY2(m.install(id, &error), qPrintable(error));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installing);
    QVERIFY(!m.install(QStringLiteral("fixture-wrong-hash"), &error)); // one install at a time
    QVERIFY(done.wait(30000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    const RunnerManager::Status s = m.status(id);
    QCOMPARE(s.state, RunnerManager::State::Installed);
    QCOMPARE(s.installedVersion, QStringLiteral("v1.0"));
    QVERIFY(QFileInfo::exists(s.executable));
    QVERIFY(m.isRunnable(id));
    QVERIFY(!QFileInfo::exists(QDir(Paths::runnerDir(id)).filePath(QStringLiteral("staging"))));

    // an older install record against the curated pin offers the update
    QFile rec(QDir(Paths::runnerDir(id)).filePath(QStringLiteral("runner.json")));
    QVERIFY(rec.open(QIODevice::ReadOnly));
    QJsonObject o = QJsonDocument::fromJson(rec.readAll()).object();
    rec.close();
    o.insert(QStringLiteral("version"), QStringLiteral("v0.9"));
    QVERIFY(rec.open(QIODevice::WriteOnly | QIODevice::Truncate));
    rec.write(QJsonDocument(o).toJson());
    rec.close();
    QCOMPARE(m.status(id).state, RunnerManager::State::UpdateAvailable);

    QSignalSpy gone(&m, &RunnerManager::uninstalled);
    QVERIFY(m.uninstall(id, &error));
    QVERIFY(gone.wait(10000));
    QVERIFY(gone.first().at(1).toBool());
    QCOMPARE(m.status(id).state, RunnerManager::State::NotInstalled);
}

// A release's fetches land in the unpacked package before it is put in place: a plain file, a zip
// archive's member, never over a file the package carries, and from the installed copy when it matches.
void TestRunners::aReleaseFetchesItsFilesIntoThePackage()
{
    if (!QFileInfo::exists(m_zip) || !QFileInfo::exists(m_sourceZip))
        QSKIP("no zip tool on this machine");
    const QString extra = m_dir.filePath(QStringLiteral("fetch-source/extra.dll"));
    QVERIFY(QDir().mkpath(QFileInfo(extra).absolutePath()));
    {
        QFile f(extra);
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write("a third-party DLL");
    }
    const QString readme = QString::fromLatin1(QCryptographicHash::hash("runner source from an archive\n", QCryptographicHash::Sha256).toHex());
    RunnerSpec spec;
    spec.id = QStringLiteral("fixture-fetches");
    spec.name = QStringLiteral("Fetches fixture");
    spec.install = RunnerSpec::Install::ReleaseAsset;
    spec.releaseTag = QStringLiteral("v1.0");
    spec.assetName = QStringLiteral("fake-1.0.zip");
    spec.assetUrl = QUrl::fromLocalFile(m_zip).toString();
    spec.assetSha256 = sha256(m_zip);
    spec.executable = QStringLiteral("native/engine");
    spec.fetches = {{QUrl::fromLocalFile(extra).toString(), sha256(extra), QStringLiteral("bin/extra.dll")},
                    {QUrl::fromLocalFile(m_sourceZip).toString(), readme, QStringLiteral("licenses/README.txt"), QStringLiteral("README"), sha256(m_sourceZip)},
                    {QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("nowhere.dll"))).toString(), QString(64, QLatin1Char('0')), QStringLiteral("runtime.dll")}};
    const auto install = [](const RunnerSpec& s) {
        RunnerInstall installer(s);
        QSignalSpy finished(&installer, &RunnerInstall::finished);
        installer.start();
        if (finished.isEmpty())
            finished.wait(30000);
        return finished.isEmpty() ? QVariantList{false, QStringLiteral("timed out")} : finished.first();
    };
    QVariantList done = install(spec);
    QVERIFY2(done.at(0).toBool(), qPrintable(done.at(1).toString()));
    const QDir app(QDir(spec.installDir()).filePath(QStringLiteral("fake-1.0"))); // the release's one folder is kept
    QCOMPARE(sha256(app.filePath(QStringLiteral("bin/extra.dll"))), sha256(extra));
    QCOMPARE(sha256(app.filePath(QStringLiteral("licenses/README.txt"))), readme);
    // read and closed at once: Windows refuses to move an install with a file open in it
    const auto contents = [](const QString& path) {
        QFile f(path);
        return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray();
    };
    QCOMPARE(contents(app.filePath(QStringLiteral("runtime.dll"))), QByteArray("runtime.dll")); // the package's own file is kept
    QVERIFY(!QFileInfo::exists(QDir(Paths::runnerDir(spec.id)).filePath(QStringLiteral("download/fetches"))));

    // an update copies an unchanged file from the installed copy: its download is not asked for again
    QVERIFY(QFile::remove(extra));
    spec.releaseTag = QStringLiteral("v1.1");
    done = install(spec);
    QVERIFY2(done.at(0).toBool(), qPrintable(done.at(1).toString()));
    QCOMPARE(contents(app.filePath(QStringLiteral("bin/extra.dll"))), QByteArray("a third-party DLL"));
    QVERIFY(QString::fromUtf8(contents(RunnerInstall::logPath(spec.id))).contains(QStringLiteral("bin/extra.dll is the installed copy's")));

    // a member that is not the pinned file is never installed
    spec.releaseTag = QStringLiteral("v1.2");
    spec.fetches[1].to = QStringLiteral("licenses/OTHER.txt");
    spec.fetches[1].sha256 = QString(64, QLatin1Char('1'));
    done = install(spec);
    QVERIFY(!done.at(0).toBool());
    QVERIFY2(done.at(1).toString().contains(QStringLiteral("does not match the pinned SHA-256")), qPrintable(done.at(1).toString()));
    QVERIFY(!QFileInfo::exists(app.filePath(QStringLiteral("licenses/OTHER.txt"))));
}

// Info-ZIP's unzip exits 1 on a zip made on Windows with backslashes between folders, having unpacked
// it into those folders all the same: that warning alone is no failure, and only from unzip
void TestRunners::unzipsBackslashWarningAloneIsNoFailure()
{
    const QStringList unzip{QStringLiteral("unzip"), QStringLiteral("-q"), QStringLiteral("a.zip")};
    const QString warning = QStringLiteral("warning:  /d/a.zip appears to use backslashes as path separators\n");
    QVERIFY(RunnerInstall::finishedCleanly(unzip, 0, {}));
    QVERIFY(RunnerInstall::finishedCleanly(unzip, 1, warning));
    QVERIFY(!RunnerInstall::finishedCleanly(unzip, 1, {}));
    QVERIFY(!RunnerInstall::finishedCleanly(unzip, 1, warning + QStringLiteral("   skipping: a.dll   unsupported compression method 99\n")));
    QVERIFY(!RunnerInstall::finishedCleanly(unzip, 2, warning));
    QVERIFY(!RunnerInstall::finishedCleanly({QStringLiteral("tar"), QStringLiteral("-xf"), QStringLiteral("a.zip")}, 1, warning));
}

// VODKA's release zips are made on Windows with backslashes between folders: an install puts each file
// in its folder, with Windows' tar and with unzip elsewhere
void TestRunners::aZipMadeOnWindowsUnpacksIntoItsFolders()
{
#ifndef Q_OS_WIN
    if (QStandardPaths::findExecutable(QStringLiteral("unzip")).isEmpty())
        QSKIP("no unzip on this machine");
#endif
    const QString zip = m_dir.filePath(QStringLiteral("windows-made.zip"));
    {
        QFile f(zip);
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write(windowsZip({{QStringLiteral("app.exe"), "program"},
                            {QStringLiteral("shader-replace\\a.dxil"), "shader"},
                            {QStringLiteral("licenses\\deep\\LICENSE.txt"), "licence"}}));
    }
    RunnerSpec spec;
    spec.id = QStringLiteral("fixture-windows-zip");
    spec.name = QStringLiteral("Windows zip fixture");
    spec.install = RunnerSpec::Install::ReleaseAsset;
    spec.releaseTag = QStringLiteral("v1.0");
    spec.assetName = QStringLiteral("windows-made.zip");
    spec.assetUrl = QUrl::fromLocalFile(zip).toString();
    spec.assetSha256 = sha256(zip);
    spec.executable = QStringLiteral("app.exe");
    RunnerInstall installer(spec);
    QSignalSpy finished(&installer, &RunnerInstall::finished);
    installer.start();
    QVERIFY(!finished.isEmpty() || finished.wait(30000));
    QVERIFY2(finished.first().at(0).toBool(), qPrintable(finished.first().at(1).toString()));
    const auto contents = [](const QString& path) {
        QFile f(path);
        return f.open(QIODevice::ReadOnly) ? f.readAll() : QByteArray();
    };
    const QDir app(spec.installDir());
    QCOMPARE(contents(app.filePath(QStringLiteral("app.exe"))), QByteArray("program"));
    QCOMPARE(contents(app.filePath(QStringLiteral("shader-replace/a.dxil"))), QByteArray("shader"));
    QCOMPARE(contents(app.filePath(QStringLiteral("licenses/deep/LICENSE.txt"))), QByteArray("licence"));
}

void TestRunners::cancellingLeavesNoFailure()
{
    if (!QFileInfo::exists(m_zip))
        QSKIP("no zip tool on this machine");
    RunnerManager m;
    const QString id = QStringLiteral("fixture-release");
    const QDir dir(Paths::runnerDir(id));
    QCOMPARE(m.status(id).state, RunnerManager::State::NotInstalled);
    for (int round = 0; round < 2; ++round) {
        QSignalSpy done(&m, &RunnerManager::installFinished);
        QString error;
        QVERIFY2(m.install(id, &error), qPrintable(error));
        QCOMPARE(m.status(id).state, RunnerManager::State::Installing);
        m.cancel();
        QVERIFY(done.count() == 1 || done.wait(10000));
        QVERIFY(!done.first().at(1).toBool());
        QCOMPARE(done.first().at(2).toString(), QStringLiteral("Cancelled."));
        // stopped, not failed: not installed, no reason to show, and nothing remembered for a restart
        const RunnerManager::Status s = m.status(id);
        QCOMPARE(s.state, RunnerManager::State::NotInstalled);
        QVERIFY2(s.error.isEmpty(), qPrintable(s.error));
        QVERIFY(!QFileInfo::exists(RunnerInstall::failurePath(id)));
        QVERIFY(!QFileInfo::exists(dir.filePath(QStringLiteral("staging"))));
        QVERIFY(!QFileInfo::exists(dir.filePath(QStringLiteral("runner.json"))));
        // and another attempt starts at once: cancelling does not keep the manager busy
        QVERIFY(m.busyId().isEmpty());
    }

    // the runner still installs normally afterwards
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QString error;
    QVERIFY2(m.install(id, &error), qPrintable(error));
    QVERIFY(done.wait(30000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QSignalSpy gone(&m, &RunnerManager::uninstalled);
    QVERIFY(m.uninstall(id, &error));
    QVERIFY(gone.wait(10000));
    QVERIFY(gone.first().at(1).toBool());
}

void TestRunners::aFailedDownloadIsRetried()
{
    // a source that is not there: every attempt fails, and the last one fails the install
    RunnerSpec spec = *Runners::find(QStringLiteral("larp"));
    spec.id = QStringLiteral("larp-retried");
    spec.assetUrl = QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("missing.zip"))).toString();
    RunnerInstall install(spec);
    QSignalSpy finished(&install, &RunnerInstall::finished);
    install.start();
    QVERIFY(finished.wait(30000));
    QVERIFY(!finished.first().at(0).toBool());
    QVERIFY2(finished.first().at(1).toString().contains(QStringLiteral("failed")), qPrintable(finished.first().at(1).toString()));
    QFile log(RunnerInstall::logPath(spec.id));
    QVERIFY(log.open(QIODevice::ReadOnly));
    const QString text = QString::fromUtf8(log.readAll());
    QCOMPARE(text.count(QStringLiteral("GET ") + spec.downloadUrl()), RunnerInstall::kDownloadAttempts);
    QCOMPARE(text.count(QStringLiteral("trying again")), RunnerInstall::kDownloadAttempts - 1);
    QVERIFY(!QFileInfo::exists(spec.installDir()));
}

// The runner's own home failing hands the download to each mirror in turn; a mirror whose bytes are not
// the pinned ones is refused like any other source, and the install record names who served the copy.
void TestRunners::aDownloadFallsBackToEachMirrorAndRecordsWhoServedIt()
{
    const QByteArray bytes("MZ the pinned program\n");
    const QString right = m_dir.filePath(QStringLiteral("mirror-right.exe"));
    const QString wrong = m_dir.filePath(QStringLiteral("mirror-wrong.exe"));
    for (const auto& [path, content] : {std::pair{right, bytes}, std::pair{wrong, QByteArray("MZ someone else's program\n")}}) {
        QFile f(path);
        QVERIFY(f.open(QIODevice::WriteOnly | QIODevice::Truncate));
        f.write(content);
    }
    RunnerSpec spec = *Runners::find(QStringLiteral("darner"));
    spec.id = QStringLiteral("mirrored-fixture");
    spec.runtimeFile.clear();
    spec.runtimeFetchArgs.clear();
    spec.runtimeHint.clear();
    spec.assetName = spec.executable = QStringLiteral("mirrored.exe");
    spec.assetSha256 = sha256(right);
    spec.assetUrl = QUrl::fromLocalFile(m_dir.filePath(QStringLiteral("gone.exe"))).toString();
    spec.mirrors = {RunnerSpec::Mirror{{}, {}, QUrl::fromLocalFile(wrong).toString()}, RunnerSpec::Mirror{{}, {}, QUrl::fromLocalFile(right).toString()}};
    {
        RunnerInstall installer(spec);
        QSignalSpy done(&installer, &RunnerInstall::finished);
        installer.start();
        QVERIFY(done.count() == 1 || done.wait(30000));
        QVERIFY2(done.first().at(0).toBool(), qPrintable(done.first().at(1).toString()));
    }
    QFile installed(QDir(spec.installDir()).filePath(spec.executable));
    QVERIFY(installed.open(QIODevice::ReadOnly));
    QCOMPARE(installed.readAll(), bytes);
    QFile record(QDir(spec.dataDir()).filePath(QStringLiteral("runner.json")));
    QVERIFY(record.open(QIODevice::ReadOnly));
    QCOMPARE(QJsonDocument::fromJson(record.readAll()).object().value(QStringLiteral("source")).toString(), QUrl::fromLocalFile(right).toString());
    QFile log(RunnerInstall::logPath(spec.id));
    QVERIFY(log.open(QIODevice::ReadOnly));
    const QString text = QString::fromUtf8(log.readAll());
    const QStringList urls = spec.downloadUrls();
    QCOMPARE(urls.size(), 3);
    // in order: the home (every attempt), the mirror with the wrong bytes (once), the right one
    QVERIFY(text.indexOf(QStringLiteral("GET ") + urls.at(0)) < text.indexOf(QStringLiteral("GET ") + urls.at(1)));
    QVERIFY(text.indexOf(QStringLiteral("GET ") + urls.at(1)) < text.indexOf(QStringLiteral("GET ") + urls.at(2)));
    QCOMPARE(text.count(QStringLiteral("GET ") + urls.at(1)), 1);
    QVERIFY2(text.contains(QStringLiteral("did not match the pinned SHA-256")), qPrintable(text));
    QFile::remove(QDir(spec.dataDir()).filePath(QStringLiteral("runner.json")));
    QDir(spec.installDir()).removeRecursively();

    // when no home serves the pinned bytes, the install fails with each one's reason and installs nothing
    spec.id = QStringLiteral("mirrored-fixture-none");
    spec.mirrors = {RunnerSpec::Mirror{{}, {}, QUrl::fromLocalFile(wrong).toString()}};
    RunnerInstall installer(spec);
    QSignalSpy done(&installer, &RunnerInstall::finished);
    installer.start();
    QVERIFY(done.count() == 1 || done.wait(30000));
    QVERIFY(!done.first().at(0).toBool());
    const QString why = done.first().at(1).toString();
    QVERIFY2(why.startsWith(QStringLiteral("No source gave")) && why.contains(QStringLiteral("pinned SHA-256")), qPrintable(why));
    QVERIFY(!QFileInfo::exists(spec.installDir()));
}

// A server that answered "not here" (404, 451) answers the same a second later: the next home is tried
// at once. A 5xx or a dropped connection is worth the retries.
void TestRunners::aRefusedDownloadIsNotRetriedButAFailingServerIs()
{
    QTcpServer server;
    QVERIFY(server.listen(QHostAddress::LocalHost));
    int status = 451;
    int requests = 0;
    connect(&server, &QTcpServer::newConnection, &server, [&] {
        while (QTcpSocket* socket = server.nextPendingConnection()) {
            connect(socket, &QTcpSocket::readyRead, socket, [&, socket] {
                if (!socket->readAll().contains("\r\n\r\n"))
                    return;
                ++requests;
                socket->write("HTTP/1.1 " + QByteArray::number(status) + " X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                socket->disconnectFromHost();
            });
            connect(socket, &QTcpSocket::disconnected, socket, &QObject::deleteLater);
        }
    });
    RunnerSpec spec = *Runners::find(QStringLiteral("larp"));
    spec.mirrors.clear();
    spec.assetUrl = QStringLiteral("http://127.0.0.1:%1/{tag}/k.zip").arg(server.serverPort());
    for (const auto& [code, attempts] : {std::pair{451, 1}, std::pair{404, 1}, std::pair{503, RunnerInstall::kDownloadAttempts}}) {
        status = code;
        requests = 0;
        spec.id = QStringLiteral("refused-%1").arg(code);
        RunnerInstall install(spec);
        QSignalSpy finished(&install, &RunnerInstall::finished);
        install.start();
        QVERIFY(finished.wait(30000));
        QVERIFY(!finished.first().at(0).toBool());
        QCOMPARE(requests, attempts);
    }
}

void TestRunners::rejectsWrongHash()
{
    if (!QFileInfo::exists(m_zip))
        QSKIP("no zip tool on this machine");
    RunnerManager m;
    const QString id = QStringLiteral("fixture-wrong-hash");
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QVERIFY(m.install(id));
    QVERIFY(done.wait(30000));
    QVERIFY(!done.first().at(1).toBool());
    QVERIFY(done.first().at(2).toString().contains(QStringLiteral("SHA-256")));
    const RunnerManager::Status s = m.status(id);
    QCOMPARE(s.state, RunnerManager::State::Failed);
    QVERIFY(s.executable.isEmpty());
    QVERIFY(!QFileInfo::exists(Runners::find(id)->installDir()));
    QVERIFY(QFileInfo::exists(m.installLogPath(id)));
    // a download whose bytes are not the pinned ones is not retried: the SHA-256 is the answer
    QFile log(m.installLogPath(id));
    QVERIFY(log.open(QIODevice::ReadOnly));
    QCOMPARE(QString::fromUtf8(log.readAll()).count(QStringLiteral("GET ")), 1);

    // a restart still says Failed, with the reason, never Not installed
    RunnerManager restarted;
    QCOMPARE(restarted.status(id).state, RunnerManager::State::Failed);
    QVERIFY(restarted.status(id).error.contains(QStringLiteral("SHA-256")));
}

void TestRunners::buildsFromSource()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    RunnerManager m;
    const QString id = QStringLiteral("fixture-source");
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QVERIFY(m.install(id));
    QVERIFY(done.wait(60000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    const RunnerManager::Status s = m.status(id);
    QCOMPARE(s.state, RunnerManager::State::Installed);
    QCOMPARE(s.installedVersion, m_commit.left(7));
    QCOMPARE(QDir::cleanPath(QFileInfo(s.executable).absolutePath()), QDir::cleanPath(Runners::find(id)->installDir()));
    QVERIFY(QFileInfo(s.executable).size() > 0);
}

RunnerSpec TestRunners::archiveRunner(const QString& id, const QString& sha256) const
{
    RunnerSpec spec = *Runners::find(id);
    spec.assetUrl = QUrl::fromLocalFile(m_sourceZip).toString();
    spec.assetSha256 = sha256;
    spec.toolchains.clear();
    spec.buildSteps = {{QStringLiteral("cmake"), QStringLiteral("-E"), QStringLiteral("copy"), QStringLiteral("README"), QStringLiteral("{targetDir}/runner.txt")}};
    spec.artifacts = {{QStringLiteral("runner.txt"), QStringLiteral("runner.txt")}};
    spec.executable = QStringLiteral("runner.txt");
    return spec;
}

// A source archive is downloaded, checked against its SHA-256, unpacked afresh and built in its root.
void TestRunners::buildsFromSourceArchive()
{
    if (!QFileInfo::exists(m_sourceZip))
        QSKIP("no zip tool on this machine");
    const RunnerSpec spec = archiveRunner(QStringLiteral("fixture-archive"), sha256(m_sourceZip));
    // a file a previous build left in the source folder does not survive the next unpack
    QVERIFY(QDir().mkpath(spec.checkoutDir()));
    QFile stale(QDir(spec.checkoutDir()).filePath(QStringLiteral("stale.rs")));
    QVERIFY(stale.open(QIODevice::WriteOnly));
    stale.close();
    RunnerInstall install(spec);
    QSignalSpy done(&install, &RunnerInstall::finished);
    install.start();
    QVERIFY(done.wait(60000));
    QVERIFY2(done.first().at(0).toBool(), qPrintable(done.first().at(1).toString()));
    const QFileInfo readme(QDir(spec.checkoutDir()).filePath(QStringLiteral("README")));
    QVERIFY(readme.exists());
    // dated when unpacked, not 2020 as in the archive, so cargo rebuilds an older archive's crates
    QVERIFY(readme.lastModified().secsTo(QDateTime::currentDateTime()) < 3600);
    QVERIFY(!QFileInfo::exists(stale.fileName()));
    QFile built(QDir(spec.installDir()).filePath(QStringLiteral("runner.txt")));
    QVERIFY(built.open(QIODevice::ReadOnly));
    QCOMPARE(built.readAll(), QByteArray("runner source from an archive\n"));
    RunnerManager m;
    QCOMPARE(m.status(spec.id).installedVersion, spec.pinnedVersion());
}

// An archive whose bytes are not the pinned ones is deleted before anything is unpacked or built.
void TestRunners::refusesSourceArchiveWithWrongHash()
{
    if (!QFileInfo::exists(m_sourceZip))
        QSKIP("no zip tool on this machine");
    const RunnerSpec spec = archiveRunner(QStringLiteral("fixture-archive-wrong-hash"), QString(64, QLatin1Char('b')));
    RunnerInstall install(spec);
    QSignalSpy done(&install, &RunnerInstall::finished);
    install.start();
    QVERIFY(done.wait(30000));
    QVERIFY(!done.first().at(0).toBool());
    QVERIFY2(done.first().at(1).toString().contains(QStringLiteral("SHA-256")), qPrintable(done.first().at(1).toString()));
    QVERIFY(!QFileInfo::exists(QDir(spec.dataDir()).filePath(QStringLiteral("download/") + spec.assetName)));
    QVERIFY(!QFileInfo::exists(QDir(spec.dataDir()).filePath(QStringLiteral("download/") + spec.assetName + QStringLiteral(".part"))));
    QVERIFY(!QFileInfo::exists(QDir(spec.checkoutDir()).filePath(QStringLiteral("README"))));
    QVERIFY(!QFileInfo::exists(QDir(spec.targetDir()).filePath(QStringLiteral("runner.txt"))));
    QVERIFY(!QFileInfo::exists(spec.installDir()));
    QFile log(RunnerInstall::logPath(spec.id));
    QVERIFY(log.open(QIODevice::ReadOnly));
    const QString text = QString::fromUtf8(log.readAll());
    QCOMPARE(text.count(QStringLiteral("GET ")), 1);
    QVERIFY2(!text.contains(QStringLiteral("== Unpacking")) && !text.contains(QStringLiteral("== Building")), qPrintable(text));
    QCOMPARE(RunnerManager().status(spec.id).state, RunnerManager::State::Failed);
}

void TestRunners::fetchFallsBackAndChecksIds()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    resetLocations();
    const QString id = QStringLiteral("fixture-remotes");
    const RunnerSpec* spec = Runners::find(id);
    QCOMPARE(spec->fetchUrls().size(), 3);
    RunnerManager m;
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QString error;
    QVERIFY2(m.install(id, &error), qPrintable(error));
    QVERIFY(done.wait(60000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QFile log(m.installLogPath(id));
    QVERIFY(log.open(QIODevice::ReadOnly));
    const QString text = QString::fromUtf8(log.readAll());
    // the first source is gone, the second has another commit and is refused, the third is the pin
    QVERIFY2(text.contains(QStringLiteral("Could not fetch from ") + spec->fetchUrls().at(0)), qPrintable(text));
    QVERIFY2(text.contains(QStringLiteral("Refused %1: it has commit ").arg(spec->fetchUrls().at(1))), qPrintable(text));
    QVERIFY2(!text.contains(QStringLiteral("Refused ") + spec->fetchUrls().at(2)), qPrintable(text));
    QProcess head;
    head.setWorkingDirectory(spec->checkoutDir());
    head.start(QStringLiteral("git"), {QStringLiteral("rev-parse"), QStringLiteral("HEAD"), QStringLiteral("HEAD^{tree}")});
    QVERIFY(head.waitForFinished());
    QCOMPARE(QString::fromLatin1(head.readAllStandardOutput()).simplified().split(QLatin1Char(' ')), (QStringList{m_commit, m_tree}));

    // the pinned commit with a tree other than the pinned one is refused at every source
    RunnerSpec wrongTree = *spec;
    wrongTree.id = QStringLiteral("fixture-remotes-wrong-tree");
    wrongTree.tree = QString(40, QLatin1Char('e'));
    RunnerInstall install(wrongTree);
    QSignalSpy finished(&install, &RunnerInstall::finished);
    install.start();
    QVERIFY(finished.wait(60000));
    QVERIFY(!finished.first().at(0).toBool());
    const QString why = finished.first().at(1).toString();
    QVERIFY2(why.startsWith(QStringLiteral("No source had Remotes fixture %1").arg(m_commit.left(7))), qPrintable(why));
    QVERIFY2(why.contains(QStringLiteral("has tree %1, not %2").arg(m_tree, wrongTree.tree)), qPrintable(why));
    QVERIFY(!QFileInfo::exists(wrongTree.installDir()));
}

QTEST_GUILESS_MAIN(TestRunners)
void TestRunners::stepProgramsUseTheStepsPath()
{
    // a cargo the install bootstrapped is on the step's PATH only, never on the launcher's
    QTemporaryDir dir;
    const QString bin = QDir(dir.path()).filePath(QStringLiteral("cargo/bin"));
    QVERIFY(QDir().mkpath(bin));
#ifdef Q_OS_WIN
    const QString cargo = QDir(bin).filePath(QStringLiteral("xsemu-test-cargo.exe"));
#else
    const QString cargo = QDir(bin).filePath(QStringLiteral("xsemu-test-cargo"));
#endif
    QFile f(cargo);
    QVERIFY(f.open(QIODevice::WriteOnly));
    f.write("#!/bin/sh\n");
    f.close();
    f.setPermissions(f.permissions() | QFileDevice::ExeOwner);
    QProcessEnvironment env;
    env.insert(QStringLiteral("PATH"), QDir::toNativeSeparators(bin));
    QCOMPARE(QFileInfo(RunnerInstall::resolveProgram(QStringLiteral("xsemu-test-cargo"), env)).canonicalFilePath(), QFileInfo(cargo).canonicalFilePath());
    QCOMPARE(RunnerInstall::resolveProgram(QStringLiteral("xsemu-test-missing"), env), QStringLiteral("xsemu-test-missing"));
    QCOMPARE(RunnerInstall::resolveProgram(cargo, {}), cargo);
}

void TestRunners::resetLocations()
{
    Paths::setRunnersFolder({});
    Paths::setRunnerLocations({});
}

void TestRunners::ensureBuilt(RunnerManager& m, const QString& id)
{
    if (m.status(id).state == RunnerManager::State::Installed)
        return;
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QString error;
    QVERIFY2(m.install(id, &error), qPrintable(error));
    QVERIFY(done.wait(60000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
}

void TestRunners::locationPersistsAcrossRestarts()
{
    QTemporaryDir dir;
    const QString ini = dir.filePath(QStringLiteral("settings.ini"));
    const QString elsewhere = dir.filePath(QStringLiteral("D/Games"));
    const QString id = QStringLiteral("fixture-wrong-hash");
    {
        AppSettings settings(ini);
        RunnerManager m;
        m.setSettings(&settings);
        QCOMPARE(m.location(id), Paths::runnersDir());
        QSignalSpy moved(&m, &RunnerManager::relocated); // its failed install's log and record come along
        QString error;
        QVERIFY2(m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error), qPrintable(error));
        QVERIFY(moved.count() == 1 || moved.wait(30000));
        QVERIFY2(moved.first().at(1).toBool(), qPrintable(moved.first().at(2).toString()));
        QCOMPARE(Paths::runnerDir(id), QDir(elsewhere).filePath(id));
        QCOMPARE(m.status(id).state, RunnerManager::State::Failed);
    }
    resetLocations();
    QCOMPARE(Paths::runnerDir(id), QDir(Paths::runnersDir()).filePath(id));

    AppSettings settings(ini);
    RunnerManager m;
    m.setSettings(&settings);
    QCOMPARE(m.location(id), QDir::cleanPath(elsewhere));
    const RunnerSpec* spec = Runners::find(id);
    QCOMPARE(spec->dataDir(), QDir(elsewhere).filePath(id));
    QCOMPARE(spec->installDir(), QDir(elsewhere).filePath(id + QStringLiteral("/app")));
    QCOMPARE(m.status(id).state, RunnerManager::State::Failed);
    QSignalSpy moved(&m, &RunnerManager::relocated);
    QVERIFY(m.relocate(id, Paths::runnersDir(), RunnerManager::Relocation::Move));
    QVERIFY(moved.count() == 1 || moved.wait(30000));
    QVERIFY(settings.runnerLocations().isEmpty()); // back in the Runners folder: nothing to remember
    resetLocations();
}

void TestRunners::moveKeepsTheInstall()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    QTemporaryDir dir;
    const QString ini = dir.filePath(QStringLiteral("settings.ini"));
    const QString elsewhere = dir.filePath(QStringLiteral("E/runners"));
    const QString id = QStringLiteral("fixture-source");
    const RunnerSpec* spec = Runners::find(id);
    {
        AppSettings settings(ini);
        RunnerManager m;
        m.setSettings(&settings);
        ensureBuilt(m, id);
        const QString oldDir = spec->dataDir();
        QSignalSpy moved(&m, &RunnerManager::relocated);
        QString error;
        QVERIFY2(m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error), qPrintable(error));
        QVERIFY(moved.count() == 1 || moved.wait(30000));
        QVERIFY2(moved.first().at(1).toBool(), qPrintable(moved.first().at(2).toString()));

        const RunnerManager::Status s = m.status(id);
        QCOMPARE(s.state, RunnerManager::State::Installed);
        QCOMPARE(s.installedVersion, m_commit.left(7));
        QCOMPARE(s.executable, QDir(elsewhere).filePath(id + QStringLiteral("/bin/runner.tar")));
        QVERIFY(QFileInfo(s.executable).size() > 0);
        QVERIFY(m.isRunnable(id));
        QVERIFY(!QFileInfo::exists(oldDir));
        QVERIFY(QFileInfo::exists(QDir(elsewhere).filePath(id + QStringLiteral("/s/README"))));

        // what a launch gets: every token and the cache follow the new folder
        const auto tokens = spec->tokens(QStringLiteral("/g"), QStringLiteral("/g/Game.exe"), QStringLiteral("T"), QStringLiteral("lockhart"), 0);
        const auto token = [&tokens](const char* name) {
            for (const auto& [k, v] : tokens)
                if (k == QLatin1String(name))
                    return QDir::fromNativeSeparators(v);
            return QString();
        };
        QCOMPARE(token("runnerDir"), QDir(elsewhere).filePath(id));
        QCOMPARE(token("installDir"), QDir(elsewhere).filePath(id + QStringLiteral("/bin")));
        QCOMPARE(RunnerSpec::expand(QStringLiteral("{runnerDir}/data/victory.toml"), tokens), QDir::toNativeSeparators(QDir(elsewhere).filePath(id)) + QStringLiteral("/data/victory.toml"));
        QCOMPARE(QDir::fromNativeSeparators(spec->resolvedCacheDir()), QDir(elsewhere).filePath(id + QStringLiteral("/cache")));
        QCOMPARE(QDir::fromNativeSeparators(m.cachePath(id)), QDir(elsewhere).filePath(id + QStringLiteral("/cache")));
    }
    resetLocations();

    // a restart: the install is found where it went
    AppSettings settings(ini);
    RunnerManager m;
    m.setSettings(&settings);
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QCOMPARE(m.status(id).executable, QDir(elsewhere).filePath(id + QStringLiteral("/bin/runner.tar")));

    // and back, so the tests after this one find it in the Runners folder
    QSignalSpy moved(&m, &RunnerManager::relocated);
    QVERIFY(m.relocate(id, Paths::runnersDir(), RunnerManager::Relocation::Move));
    QVERIFY(moved.count() == 1 || moved.wait(30000));
    QVERIFY(moved.first().at(1).toBool());
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    resetLocations();
}

void TestRunners::moveCopiesAcrossDrives()
{
    QTemporaryDir dir;
    const QString from = dir.filePath(QStringLiteral("C/runners/victory-dexnom"));
    const QString to = dir.filePath(QStringLiteral("D/runners/victory-dexnom"));
    QVERIFY(QDir().mkpath(from + QStringLiteral("/bin")));
    QVERIFY(QDir().mkpath(from + QStringLiteral("/t/x86_64-pc-windows-msvc/release")));
    QVERIFY(QDir().mkpath(from + QStringLiteral("/t/release/incremental"))); // empty folders come along too
    for (const auto& [path, size] : {qMakePair(QStringLiteral("bin/victory.exe"), 4096), qMakePair(QStringLiteral("runner.json"), 120),
                                     qMakePair(QStringLiteral("t/x86_64-pc-windows-msvc/release/victory-warm.exe"), 70000)}) {
        QFile f(QDir(from).filePath(path));
        QVERIFY(f.open(QIODevice::WriteOnly));
        f.write(QByteArray(size, 'x'));
    }
    qint64 last = -1;
    qint64 total = -1;
    QString error;
    QString note;
    QVERIFY2(RunnerManager::moveFolder(from, to, QStringLiteral("bin/victory.exe"), &error, &note,
                                       [&](qint64 d, qint64 t) {
                                           last = d;
                                           total = t;
                                       },
                                       false),
             qPrintable(error));
    QVERIFY(note.isEmpty());
    QCOMPARE(total, qint64(4096 + 120 + 70000));
    QCOMPARE(last, total);
    QVERIFY(!QFileInfo::exists(from));
    QCOMPARE(QFileInfo(QDir(to).filePath(QStringLiteral("bin/victory.exe"))).size(), qint64(4096));
    QCOMPARE(QFileInfo(QDir(to).filePath(QStringLiteral("t/x86_64-pc-windows-msvc/release/victory-warm.exe"))).size(), qint64(70000));
    QVERIFY(QFileInfo(QDir(to).filePath(QStringLiteral("t/release/incremental"))).isDir());

    // a missing source fails and leaves nothing half-copied behind
    QVERIFY(!RunnerManager::moveFolder(dir.filePath(QStringLiteral("nothing")), dir.filePath(QStringLiteral("D/x")), QStringLiteral("bin/victory.exe"), &error, &note, {}, false));
    QVERIFY(!QFileInfo::exists(dir.filePath(QStringLiteral("D/x"))));
}

void TestRunners::rebuildThere()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    QTemporaryDir dir;
    AppSettings settings(dir.filePath(QStringLiteral("settings.ini")));
    RunnerManager m;
    m.setSettings(&settings);
    const QString id = QStringLiteral("fixture-source");
    ensureBuilt(m, id);
    const QString oldDir = Runners::find(id)->dataDir();
    const QString elsewhere = dir.filePath(QStringLiteral("F"));
    QSignalSpy done(&m, &RunnerManager::installFinished);
    QString error;
    QVERIFY2(m.relocate(id, elsewhere, RunnerManager::Relocation::Rebuild, &error), qPrintable(error));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installing);
    QVERIFY(done.wait(60000));
    QVERIFY2(done.first().at(1).toBool(), qPrintable(done.first().at(2).toString()));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QCOMPARE(m.status(id).executable, QDir(elsewhere).filePath(id + QStringLiteral("/bin/runner.tar")));
    QTRY_VERIFY_WITH_TIMEOUT(!QFileInfo::exists(oldDir), 10000);
    QCOMPARE(settings.runnerLocations().value(id), QDir::cleanPath(elsewhere));
    QSignalSpy gone(&m, &RunnerManager::uninstalled);
    QVERIFY(m.uninstall(id));
    QVERIFY(gone.wait(10000));
    QVERIFY(m.relocate(id, Paths::runnersDir(), RunnerManager::Relocation::Move));
    resetLocations();
}

void TestRunners::closingDuringARebuildKeepsTheOldLocation()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    QTemporaryDir dir;
    AppSettings settings(dir.filePath(QStringLiteral("settings.ini")));
    const QString id = QStringLiteral("fixture-source");
    const QString elsewhere = dir.filePath(QStringLiteral("I"));
    {
        RunnerManager m;
        m.setSettings(&settings);
        ensureBuilt(m, id);
        QString error;
        QVERIFY2(m.relocate(id, elsewhere, RunnerManager::Relocation::Rebuild, &error), qPrintable(error));
        // a rebuild writes the new folder down before it builds; the launcher closes while it builds
        QCOMPARE(settings.runnerLocations().value(id), QDir::cleanPath(elsewhere));
    }
    // the build never finished, so the copy that works is the old one and the settings point there again
    QVERIFY2(settings.runnerLocations().value(id).isEmpty(), qPrintable(settings.runnerLocations().value(id)));
    RunnerManager m;
    m.setSettings(&settings);
    QCOMPARE(Runners::find(id)->dataDir(), QDir(Paths::runnersDir()).filePath(id));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QVERIFY(m.isRunnable(id));
    resetLocations();
}

/// The destructor rolls a move-and-rebuild back through the settings. `Services` owns both and today
/// declares the settings first, but nothing in either class requires that: with the settings destroyed
/// first the manager must find nothing to roll back rather than reach into a dead object.
void TestRunners::closingAfterTheSettingsAreGoneHasNothingToRollBack()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    QTemporaryDir dir;
    const QString id = QStringLiteral("fixture-source");
    const QString elsewhere = dir.filePath(QStringLiteral("I"));
    auto* settings = new AppSettings(dir.filePath(QStringLiteral("settings.ini")));
    auto* manager = new RunnerManager;
    manager->setSettings(settings);
    ensureBuilt(*manager, id);
    QString error;
    QVERIFY2(manager->relocate(id, elsewhere, RunnerManager::Relocation::Rebuild, &error), qPrintable(error));
    delete settings;
    delete manager;
    resetLocations();
}

void TestRunners::refusesWhileBusy()
{
    QTemporaryDir dir;
    AppSettings settings(dir.filePath(QStringLiteral("settings.ini")));
    RunnerManager m;
    m.setSettings(&settings);
    const QString id = QStringLiteral("fixture-source");
    const QString elsewhere = dir.filePath(QStringLiteral("G"));

    // a game or a pre-cache running with it (EmulatorController, WarmupController through Services)
    m.setInUseCheck([id](const QString& which) { return which == id ? QStringLiteral("Source fixture is running Signal Garden; stop the game first.") : QString(); });
    QString error;
    QVERIFY(!m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error));
    QCOMPARE(error, QStringLiteral("Source fixture is running Signal Garden; stop the game first."));
    QVERIFY(m.relocate(QStringLiteral("fixture-release"), elsewhere, RunnerManager::Relocation::Move, &error)); // another runner is free
    QVERIFY(m.relocate(QStringLiteral("fixture-release"), Paths::runnersDir(), RunnerManager::Relocation::Move, &error));
    m.setInUseCheck({});

    // installing or building
    if (m_haveGit) {
        QSignalSpy done(&m, &RunnerManager::installFinished);
        QVERIFY(m.install(id));
        QVERIFY(!m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error));
        QVERIFY2(error.contains(QStringLiteral("is building")), qPrintable(error));
        QVERIFY(!m.relocate(id, elsewhere, RunnerManager::Relocation::Rebuild, &error));
        const QByteArray env = qgetenv("XSEMU_RUNNERS_DIR");
        qunsetenv("XSEMU_RUNNERS_DIR");
        QVERIFY(!m.setRunnersFolder(elsewhere, &error)); // it bootstraps into the Runners folder
        qputenv("XSEMU_RUNNERS_DIR", env);
        QVERIFY2(error.contains(QStringLiteral("installing")), qPrintable(error));
        QVERIFY(done.wait(60000));
        QVERIFY(m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error));
        QVERIFY(m.busyReason(id).isEmpty() || m.status(id).state == RunnerManager::State::Moving);
        QSignalSpy moved(&m, &RunnerManager::relocated);
        if (m.status(id).state == RunnerManager::State::Moving) {
            QVERIFY(!m.install(id, &error)); // and while it moves
            QVERIFY2(error.contains(QStringLiteral("being moved")), qPrintable(error));
            QVERIFY(!m.uninstall(id, &error));
            QVERIFY(moved.wait(30000));
        }
        QVERIFY(m.relocate(id, Paths::runnersDir(), RunnerManager::Relocation::Move, &error));
        QTRY_COMPARE_WITH_TIMEOUT(m.status(id).state, RunnerManager::State::Installed, 30000);
    }

    // a folder that already has one, or its own folder
    QVERIFY(QDir().mkpath(QDir(elsewhere).filePath(id + QStringLiteral("/stuff"))));
    QVERIFY(!m.relocate(id, elsewhere, RunnerManager::Relocation::Move, &error));
    QVERIFY2(error.contains(QStringLiteral("already has")), qPrintable(error));
    QVERIFY(!m.relocate(id, Runners::find(id)->dataDir(), RunnerManager::Relocation::Move, &error));
    QVERIFY(!m.relocate(QStringLiteral("xsemu"), elsewhere, RunnerManager::Relocation::Move, &error));
    resetLocations();
}

void TestRunners::runnersFolderKeepsInstalledRunners()
{
    QTemporaryDir dir;
    const QByteArray env = qgetenv("XSEMU_RUNNERS_DIR");
    qunsetenv("XSEMU_RUNNERS_DIR");
    const QString ini = dir.filePath(QStringLiteral("settings.ini"));
    const QString a = dir.filePath(QStringLiteral("A"));
    const QString b = dir.filePath(QStringLiteral("B"));
    {
        AppSettings settings(ini);
        settings.setRunnersFolder(a);
        RunnerManager m;
        m.setSettings(&settings);
        QCOMPARE(Paths::runnersDir(), QDir::cleanPath(a));
        // one installed runner in A
        const RunnerSpec* k = Runners::find(QStringLiteral("fixture-release"));
        QVERIFY(QDir().mkpath(QDir(k->installDir()).filePath(QStringLiteral("native"))));
        QFile exe(QDir(k->installDir()).filePath(k->executable));
        QVERIFY(exe.open(QIODevice::WriteOnly));
        exe.write("engine");
        exe.close();
        QFile rec(QDir(k->dataDir()).filePath(QStringLiteral("runner.json")));
        QVERIFY(rec.open(QIODevice::WriteOnly));
        rec.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), k->id}, {QStringLiteral("version"), k->pinnedVersion()}, {QStringLiteral("executable"), k->executable}}).toJson());
        rec.close();
        QCOMPARE(m.status(k->id).state, RunnerManager::State::Installed);

        QString error;
        QVERIFY2(m.setRunnersFolder(b, &error), qPrintable(error));
        QCOMPARE(Paths::runnersDir(), QDir::cleanPath(b));
        QCOMPARE(m.status(k->id).state, RunnerManager::State::Installed); // it stayed in A
        QCOMPARE(k->dataDir(), QDir(a).filePath(k->id));
        QCOMPARE(Runners::find(QStringLiteral("fixture-source"))->dataDir(), QDir(b).filePath(QStringLiteral("fixture-source")));
    }
    resetLocations();
    {
        AppSettings settings(ini);
        RunnerManager m;
        m.setSettings(&settings);
        QCOMPARE(Paths::runnersDir(), QDir::cleanPath(b));
        QCOMPARE(m.status(QStringLiteral("fixture-release")).state, RunnerManager::State::Installed);
        QCOMPARE(Runners::find(QStringLiteral("fixture-release"))->dataDir(), QDir(a).filePath(QStringLiteral("fixture-release")));
        QVERIFY(m.setRunnersFolder({}));
        QCOMPARE(Paths::runnersDir(), Paths::defaultRunnersDir());
        QVERIFY(settings.runnersFolder().isEmpty());
    }
    resetLocations();
    qputenv("XSEMU_RUNNERS_DIR", env);
    {
        AppSettings settings(ini);
        RunnerManager m;
        m.setSettings(&settings);
        QString error;
        QVERIFY(!m.setRunnersFolder(b, &error)); // the environment wins
        QVERIFY(error.contains(QStringLiteral("XSEMU_RUNNERS_DIR")));
    }
    resetLocations();
}

void TestRunners::freeSpaceWarning()
{
    constexpr qint64 gb = 1024LL * 1024 * 1024;
    QString asked;
    DiskSpace::setFreeBytesFunction([&asked](const QString& path) {
        asked = path;
        return 5 * gb;
    });
    DiskSpace::Check c = DiskSpace::checkRunnerFolder(m_dir.filePath(QStringLiteral("not/made/yet")));
    QCOMPARE(asked, m_dir.filePath(QStringLiteral("not/made/yet")));
    QVERIFY(c.low);
    QCOMPARE(c.freeBytes, 5 * gb);
    QVERIFY2(c.text.startsWith(QStringLiteral("Only 5.0 GB free")) && c.text.contains(QStringLiteral("20.0 GB")), qPrintable(c.text));
    DiskSpace::setFreeBytesFunction([](const QString&) { return DiskSpace::kRunnerLowBytes; });
    c = DiskSpace::checkRunnerFolder(m_dir.path());
    QVERIFY(!c.low);
    QVERIFY2(c.text.endsWith(QStringLiteral(" free on ") + c.drive), qPrintable(c.text));
    DiskSpace::setFreeBytesFunction([](const QString&) { return DiskSpace::kRunnerLowBytes - 1; });
    QVERIFY(DiskSpace::checkRunnerFolder(m_dir.path()).low);
    DiskSpace::setFreeBytesFunction([](const QString&) { return qint64(-1); });
    c = DiskSpace::checkRunnerFolder(m_dir.path());
    QVERIFY(!c.low);
    QVERIFY(c.text.contains(QStringLiteral("unknown")));
    DiskSpace::setFreeBytesFunction(nullptr);
    QVERIFY(DiskSpace::freeBytes(m_dir.filePath(QStringLiteral("not/made/yet"))) > 0); // the real drive, from the nearest folder that exists
}

void TestRunners::uninstallDeletesOffTheUiThread()
{
    if (!m_haveGit)
        QSKIP("git is not installed");
    RunnerManager m;
    const QString id = QStringLiteral("fixture-source");
    ensureBuilt(m, id);
    const QString dir = Runners::find(id)->dataDir();
    QVERIFY(QFileInfo::exists(QDir(dir).filePath(QStringLiteral("t"))));
    QSignalSpy gone(&m, &RunnerManager::uninstalled);
    QString error;
    QVERIFY2(m.uninstall(id, &error), qPrintable(error));
    // the delete runs on a worker; until it lands the runner is Uninstalling and nothing else may start
    QCOMPARE(m.status(id).state, RunnerManager::State::Uninstalling);
    QVERIFY(!m.isRunnable(id));
    QVERIFY(!m.install(id, &error));
    QVERIFY2(error.contains(QStringLiteral("being uninstalled")), qPrintable(error));
    QVERIFY(!m.uninstall(id, &error));
    QVERIFY(!m.relocate(id, m_dir.filePath(QStringLiteral("H")), RunnerManager::Relocation::Move, &error));
    QVERIFY(gone.wait(10000));
    QCOMPARE(gone.first().at(0).toString(), id);
    QVERIFY2(gone.first().at(1).toBool(), qPrintable(gone.first().at(2).toString()));
    QCOMPARE(m.status(id).state, RunnerManager::State::NotInstalled);
    QVERIFY(!QFileInfo::exists(dir));
    QVERIFY(m.busyReason(id).isEmpty());
}

void TestRunners::uninstallRefusedWhileInUse()
{
    RunnerManager m;
    const QString id = QStringLiteral("fixture-release");
    const RunnerSpec* k = Runners::find(id);
    QVERIFY(QDir().mkpath(QDir(k->installDir()).filePath(QStringLiteral("native"))));
    QFile exe(QDir(k->installDir()).filePath(k->executable));
    QVERIFY(exe.open(QIODevice::WriteOnly));
    exe.write("engine");
    exe.close();
    QFile rec(QDir(k->dataDir()).filePath(QStringLiteral("runner.json")));
    QVERIFY(rec.open(QIODevice::WriteOnly));
    rec.write(QJsonDocument(QJsonObject{{QStringLiteral("id"), id}, {QStringLiteral("version"), k->pinnedVersion()}, {QStringLiteral("executable"), k->executable}}).toJson());
    rec.close();
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);

    m.setInUseCheck([id](const QString& which) { return which == id ? QStringLiteral("Release fixture is running Signal Garden; stop the game first.") : QString(); });
    QString error;
    QVERIFY(!m.uninstall(id, &error));
    QCOMPARE(error, QStringLiteral("Release fixture is running Signal Garden; stop the game first."));
    QCOMPARE(m.status(id).state, RunnerManager::State::Installed);
    QVERIFY(QFileInfo::exists(rec.fileName()));

    m.setInUseCheck({});
    QSignalSpy gone(&m, &RunnerManager::uninstalled);
    QVERIFY(m.uninstall(id, &error));
    QVERIFY(gone.wait(10000));
    QCOMPARE(m.status(id).state, RunnerManager::State::NotInstalled);
}

#include "tst_runners.moc"
