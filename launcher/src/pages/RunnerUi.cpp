#include "RunnerUi.h"

#include "app/Services.h"
#include "core/DiskSpace.h"
#include "core/Format.h"
#include "core/HardwareInfo.h"
#include "core/Paths.h"
#include "widgets/ChoiceCard.h"
#include "widgets/Badge.h"
#include "widgets/Button.h"
#include "widgets/Card.h"
#include "widgets/Dialog.h"
#include "widgets/Icon.h"
#include "widgets/Motion.h"
#include "widgets/InfoNote.h"
#include "widgets/Text.h"

#include <QButtonGroup>
#include <QDesktopServices>
#include <QDir>
#include <QFileDialog>
#include <algorithm>
#include <QGridLayout>
#include <QHBoxLayout>
#include <memory>
#include <optional>
#include <QLocale>
#include <QPointer>
#include <QRegularExpression>
#include <QUrl>
#include <QVBoxLayout>

namespace RunnerUi {

QString owner(const RunnerSpec& spec)
{
    if (spec.shipsWithLauncher())
        return QStringLiteral("built in");
    const QString who = spec.author.isEmpty() ? spec.repo.section(QLatin1Char('/'), 0, 0) : spec.author;
    if (spec.isLocal())
        return spec.repo.isEmpty() ? QStringLiteral("local folder") : QStringLiteral("by %1").arg(who);
    // shared with no repository and no author named: the card's Source says where it is from
    return who.isEmpty() ? QString() : QStringLiteral("by %1").arg(who);
}

QString sourceLine(const RunnerSpec& spec)
{
    if (spec.isLocal() || spec.fromLabel().isEmpty())
        return spec.sourceLabel();
    return spec.repo.isEmpty() ? spec.fromLabel() : QStringLiteral("%1 \u00B7 %2").arg(spec.fromLabel(), spec.repo);
}

QWidget* sourceLink(const RunnerSpec& spec, const QString& text)
{
    if (spec.isLocal() || spec.source.url.isEmpty())
        return new Label(text, Label::Style::Small, Theme::Role::Text2);
    auto* link = new Button(text, Button::Variant::Link, Button::Size::Tiny, QStringLiteral("external"));
    const QUrl url(spec.source.url);
    link->setToolTip(spec.source.url);
    QObject::connect(link, &Button::clicked, link, [url] { QDesktopServices::openUrl(url); });
    return link;
}

QString displayName(const RunnerSpec& spec)
{
    // Custom runners can share a name ("VIctory-NVIDIA" twice); the description
    // tells them apart wherever a name alone would not.
    if (spec.custom && !spec.summary.isEmpty())
        return QStringLiteral("%1 — %2").arg(spec.name, spec.summary);
    return spec.name;
}

// The detail that tells colliding custom runners apart: the local folder's own name
// (the full path when even that collides), or the repository for a remote one.
// "" when the display name is unique in context.
QString disambiguator(const RunnerSpec& spec, const QList<const RunnerSpec*>& context)
{
    if (!spec.custom)
        return {};
    const QString base = displayName(spec);
    int hits = 0;
    for (const RunnerSpec* other : context) {
        if (other && displayName(*other) == base && ++hits > 1)
            break;
    }
    if (hits < 2)
        return {};
    if (spec.isLocal() && !spec.localSource.isEmpty()) {
        const QString folder = QDir(spec.localSource).dirName();
        for (const RunnerSpec* other : context) {
            if (other != &spec && other && other->isLocal() && displayName(*other) == base
                && QDir(other->localSource).dirName() == folder)
                return QDir::toNativeSeparators(spec.localSource);
        }
        return folder;
    }
    return spec.repo;
}

QString displayName(const RunnerSpec& spec, const QList<const RunnerSpec*>& context)
{
    const QString detail = disambiguator(spec, context);
    if (detail.isEmpty())
        return displayName(spec);
    return QStringLiteral("%1 (%2)").arg(displayName(spec), detail);
}

QString repoLine(const RunnerSpec& spec, const QString& latest)
{
    QStringList parts;
    if (spec.isLocal() || spec.fromLabel().isEmpty())
        parts << spec.sourceLabel();
    else if (!spec.repo.isEmpty())
        parts << spec.repo;
    if (spec.shipsWithLauncher())
        parts << QStringLiteral("launcher %1").arg(QStringLiteral(XSEMU_VERSION));
    else if (!spec.pinnedVersion().isEmpty()) {
        const QString pinned = spec.custom ? spec.pinnedVersion().left(7) : spec.pinnedVersion();
        // a pin behind its repository is said plainly, so a fresh install's older release is no surprise
        parts << (latest.isEmpty() ? QStringLiteral("pinned %1").arg(pinned)
                                   : QStringLiteral("pinned %1, latest %2 available").arg(pinned, latest));
    }
    if (!spec.licence.isEmpty())
        parts << spec.licence;
    return parts.join(QStringLiteral(" \u00B7 "));
}

QString provenance(const RunnerSpec& spec)
{
    if (spec.isLocal())
        return QStringLiteral("Local folder source. It is built as-is and has not been reviewed by XSEmu.");
    if (spec.custom)
        return QStringLiteral("User-added source. The pinned commit has not been reviewed by XSEmu.");
    if (spec.buildsFromArchive())
        return QStringLiteral("Community build, pinned source archive checked against its SHA-256. Built from source on this PC.");
    if (spec.install == RunnerSpec::Install::BuildFromSource)
        return QStringLiteral("Community build, pinned version. Built from source on this PC.");
    return QStringLiteral("Community build, pinned release, checked against its SHA-256.");
}

Badge* vendorBadge(const RunnerSpec& spec)
{
    if (spec.badge.isEmpty())
        return nullptr;
    auto* b = new Badge(spec.badge, Theme::Tone::Neutral, Badge::Kind::Outline);
    b->setIcon(QStringLiteral("chip"));
    return b;
}

void updatePrecacheBadge(Badge* badge, const RunnerSpec& spec, bool coreWarmupEnabled)
{
    const bool supported = spec.supportsPrecache();
    const bool coreDisabled = spec.speaksCoreProtocol() && !coreWarmupEnabled;
    QString text = supported ? QStringLiteral("Precaching supported") : QStringLiteral("Precaching unsupported");
    if (supported && !spec.precacheMethod.isEmpty())
        text += QStringLiteral(" · ") + spec.precacheMethod;
    if (coreDisabled)
        text += QStringLiteral(" (off in Settings)");
    badge->setText(text);
    badge->setTone(supported && !coreDisabled ? Theme::Tone::Success : Theme::Tone::Neutral);
    badge->setToolTip(coreDisabled ? QStringLiteral("The XSEmu Core warm-up is turned off in Settings.")
                                   : supported ? spec.precacheNote : spec.precacheUnsupportedReason());
}

void updateStatusBadge(Badge* b, const RunnerManager::Status& st)
{
    using S = RunnerManager::State;
    b->setDotVisible(true);
    switch (st.state) {
    case S::BuiltIn:
    case S::Installed: b->setText(QStringLiteral("Installed")); b->setTone(Theme::Tone::Success); break;
    case S::UpdateAvailable:
        if (st.mustUpdate) {
            b->setText(QStringLiteral("Update required: %1").arg(st.updateVersion));
            b->setTone(Theme::Tone::Warning);
            break;
        }
        b->setText(st.updateVersion.isEmpty() ? QStringLiteral("Update available") : QStringLiteral("Update available: %1").arg(st.updateVersion));
        b->setTone(Theme::Tone::Accent);
        break;
    case S::NotInstalled: b->setText(QStringLiteral("Not installed")); b->setTone(Theme::Tone::Neutral); break;
    case S::Unavailable: b->setText(QStringLiteral("Not available on this PC")); b->setTone(Theme::Tone::Neutral); break;
    case S::Failed: b->setText(QStringLiteral("Install failed")); b->setTone(Theme::Tone::Danger); break;
    case S::Missing: b->setText(QStringLiteral("Not found")); b->setTone(Theme::Tone::Warning); break;
    case S::Uninstalling: b->setText(QStringLiteral("Uninstalling")); b->setTone(Theme::Tone::Neutral); break;
    case S::Moving: {
        const bool known = st.progress.total > 0 && st.progress.done >= 0;
        b->setText(known ? QStringLiteral("Moving \u00B7 %1%").arg(qRound(100.0 * double(st.progress.done) / double(st.progress.total))) : QStringLiteral("Moving"));
        b->setTone(Theme::Tone::Accent);
        break;
    }
    case S::Installing: {
        const QString verb = st.progress.phase == 1 && st.progress.step == QLatin1String("Building") ? QStringLiteral("Building") : QStringLiteral("Installing");
        const bool known = st.progress.total > 0 && st.progress.done >= 0;
        b->setText(known ? QStringLiteral("%1 \u00B7 %2%").arg(verb).arg(qRound(100.0 * double(st.progress.done) / double(st.progress.total))) : verb);
        b->setTone(Theme::Tone::Accent);
        break;
    }
    }
}

Badge* statusBadge(const RunnerManager::Status& status, bool)
{
    auto* b = new Badge;
    updateStatusBadge(b, status);
    return b;
}

QString versionLabel(const RunnerSpec& spec, const QString& version)
{
    if (version.isEmpty())
        return {};
    static const QRegularExpression commit(QStringLiteral("^[0-9a-f]{7,40}$"), QRegularExpression::CaseInsensitiveOption);
    if (spec.install == RunnerSpec::Install::BuildFromSource && commit.match(version).hasMatch())
        return QStringLiteral("commit %1").arg(version.left(7));
    return version;
}

QString statusDetail(Services& s, const RunnerSpec& spec, const RunnerManager::Status& st)
{
    using S = RunnerManager::State;
    switch (st.state) {
    case S::BuiltIn: return QStringLiteral("Built in. Can't be uninstalled.");
    case S::Installed:
    case S::UpdateAvailable: {
        const QDateTime at = s.runners.installedAt(spec.id);
        const QString when = at.isValid() ? QStringLiteral("installed %1").arg(QLocale().toString(at.date(), QStringLiteral("d MMM"))) : QStringLiteral("installed");
        const QString have = versionLabel(spec, st.installedVersion);
        if (st.state == S::UpdateAvailable)
            return QStringLiteral("%1 \u2192 %2").arg(have, st.updateVersion.isEmpty() ? spec.pinnedVersion() : st.updateVersion);
        const qint64 bytes = s.runners.installedBytes(spec.id);
        QStringList parts;
        if (!have.isEmpty())
            parts << have;
        parts << when;
        if (bytes >= 0)
            parts << Format::bytes(bytes);
        return parts.join(QStringLiteral(" \u00B7 "));
    }
    case S::Installing: return QStringLiteral("Since %1").arg(QLocale().toString(st.progress.startedAt.time(), QLocale::ShortFormat));
    case S::Uninstalling: return QStringLiteral("Deleting %1").arg(st.progress.detail);
    case S::Moving:
        return st.progress.total > 0 ? QStringLiteral("Moving to %1 \u00B7 %2 of %3").arg(st.progress.detail, Format::bytes(st.progress.done), Format::bytes(st.progress.total))
                                     : QStringLiteral("Moving to %1").arg(st.progress.detail);
    case S::NotInstalled:
        return spec.install == RunnerSpec::Install::BuildFromSource ? QStringLiteral("Builds from source on this PC; build time not measured yet.")
                                                                    : QStringLiteral("Downloads %1").arg(spec.assetName);
    case S::Unavailable:
        if (!spec.replacedBy.isEmpty())
            return QStringLiteral("Replaced by %1, which installs in its place.").arg((Runners::find(spec.replacedBy) ? Runners::find(spec.replacedBy)->name : spec.replacedBy));
        if (!spec.withdrawn.isEmpty())
            return spec.withdrawn;
        return !spec.availableHere() ? spec.notHereReason() : QStringLiteral("No version is pinned yet.");
    case S::Failed: return st.error;
    case S::Missing: return QStringLiteral("Its folder %1 is gone.").arg(QDir::toNativeSeparators(spec.dataDir()));
    }
    return {};
}

Runners::Recommendation recommendation(Services& s)
{
    const HardwareInfo& hw = s.hardware.info();
    return Runners::recommend(hw.gpuVendorId, hw.gpuName, hw.dedicatedVramBytes, hw.totalRamBytes,
                              [&s](const QString& id) { return s.runners.isInstallable(id); }, {Runners::windowsBuild(), hw.gpuUploadHeaps, hw.meshShaders});
}

QString runtimeWarning(const RunnerSpec& spec)
{
    if (spec.runtimeProblem().isEmpty())
        return {};
    return QStringLiteral("Windows 10 needs %1").arg(QFileInfo(spec.runtimeFile).fileName());
}

QString runtimeWarningDetail(const RunnerSpec& spec) { return spec.runtimeProblem(); }

QString recommendedBadge(const Runners::Recommendation& rec)
{
    return rec.lowVram ? QStringLiteral("Recommended for low-VRAM GPUs") : QStringLiteral("Recommended for your GPU");
}

QList<const RunnerSpec*> displayOrder(Services& s, const QString& first)
{
    const QString recommended = recommendation(s).runnerId;
    QList<const RunnerSpec*> order = s.runners.specs();
    auto rank = [&](const RunnerSpec* r) {
        if (!first.isEmpty() && r->id == first)
            return 0;
        if (r->shipsWithLauncher())
            return 1;
        if (r->id == recommended)
            return 2;
        return s.runners.isRunnable(r->id) ? 3 : 4;
    };
    std::stable_sort(order.begin(), order.end(), [&](const RunnerSpec* a, const RunnerSpec* b) { return rank(a) < rank(b); });
    return order;
}

namespace {

QString fromHeading(RunnerSpec::Term::From from)
{
    switch (from) {
    case RunnerSpec::Term::From::Runner:
        return QStringLiteral("The runner");
    case RunnerSpec::Term::From::Package:
        return QStringLiteral("In its download");
    case RunnerSpec::Term::From::Fetch:
        return QStringLiteral("Fetched from their publishers when it installs");
    case RunnerSpec::Term::From::Build:
        return QStringLiteral("Downloaded to build it on this PC");
    case RunnerSpec::Term::From::Runtime:
        return QStringLiteral("Downloaded by the runner itself, when it asks");
    }
    return {};
}

QString licenceText(const RunnerSpec::Term& term)
{
    return term.unknown() ? QStringLiteral("Licence unknown") : term.licence;
}

// the part's licence as a link to its text, or a warning that nobody knows it
QWidget* licenceLink(const RunnerSpec::Term& term, const QString& text, Button::Size size)
{
    if (term.unknown()) {
        // lined up with a link's icon and text
        auto* w = new QWidget;
        auto* h = new QHBoxLayout(w);
        h->setContentsMargins(10, 0, 10, 0);
        h->setSpacing(7);
        h->addWidget(new IconView(QStringLiteral("warning"), Theme::Role::Warning, 15), 0, Qt::AlignVCenter);
        h->addWidget(new Label(text, Label::Style::Small, Theme::Role::Warning), 0, Qt::AlignVCenter);
        w->setFixedHeight(int(size));
        w->setToolTip(QStringLiteral("Nobody knows its licence: it comes with none of its own."));
        return w;
    }
    auto* link = new Button(text, Button::Variant::Link, size, QStringLiteral("external"));
    link->setToolTip(term.url);
    QObject::connect(link, &Button::clicked, link, [url = QUrl(term.url)] { QDesktopServices::openUrl(url); });
    return link;
}

void openInstallConfirm(QWidget* window, Services& s, const QString& runnerId, std::function<void()> confirmed);

}

void withTerms(QWidget* window, Services& s, const QString& runnerId, const QString& verb, std::function<void()> accepted)
{
    if (s.runners.termsAccepted(runnerId)) {
        accepted();
        return;
    }
    openTerms(window, s, runnerId, verb, std::move(accepted));
}

void openTerms(QWidget* window, Services& s, const QString& runnerId, const QString& verb, std::function<void()> accepted)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec || spec->terms.isEmpty())
        return;
    const QString before = s.settings.acceptedRunnerTerms(runnerId);
    const bool changed = !before.isEmpty() && before != spec->termsKey();
    auto* d = new Dialog(window, 560);
    d->setObjectName(QStringLiteral("termsDialog"));
    d->setIcon(QStringLiteral("file"), int(Theme::Tone::Accent));
    d->setTitle(QStringLiteral("Terms for %1").arg(spec->name));
    auto* lead = new Label(QStringLiteral("%1 and the files that come with it are made by their authors and vendors, and each comes under its own licence "
                                          "and terms, not from XSEmu. XSEmu Launcher only downloads and installs them for you. Read them, then accept "
                                          "them all to continue.")
                               .arg(spec->name),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    if (changed) {
        d->body()->addSpacing(10);
        auto* note = new InfoNote(QStringLiteral("These terms changed since you last accepted them for %1: a part was added or its terms are new.").arg(spec->name),
                                  Theme::Tone::Warning, QStringLiteral("warning"));
        note->setObjectName(QStringLiteral("termsChanged"));
        note->setSizePolicy(QSizePolicy::Preferred, QSizePolicy::Minimum);
        d->body()->addWidget(note);
    }
    d->body()->addSpacing(14);

    auto* table = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    table->setObjectName(QStringLiteral("termsList"));
    auto* v = new QVBoxLayout(table);
    v->setContentsMargins(14, 12, 14, 12);
    v->setSpacing(6);
    int unknown = 0;
    std::optional<RunnerSpec::Term::From> group;
    for (const RunnerSpec::Term& term : spec->terms) {
        if (group != term.from) {
            if (group)
                v->addSpacing(8);
            group = term.from;
            v->addWidget(new Label(fromHeading(term.from), Label::Style::Caps, Theme::Role::Text3));
        }
        unknown += term.unknown() ? 1 : 0;
        auto* row = new QVBoxLayout;
        row->setSpacing(0);
        auto* name = new Label(term.name, Label::Style::SmallMedium, Theme::Role::Text);
        name->setWordWrap(true);
        row->addWidget(name);
        row->addWidget(licenceLink(term, licenceText(term), Button::Size::Tiny), 0, Qt::AlignLeft);
        if (!term.note.isEmpty()) {
            auto* note = new Label(term.note, Label::Style::Caption, Theme::Role::Text3);
            note->setWordWrap(true);
            row->addWidget(note);
        }
        v->addLayout(row);
        v->addSpacing(4);
    }
    d->body()->addWidget(table);
    d->body()->addSpacing(10);
    const QString unknownLine = unknown ? QStringLiteral(" Nobody knows the licence of %1 of them, so its terms cannot be read before you accept.").arg(unknown == 1 ? QStringLiteral("one") : QString::number(unknown))
                                        : QString();
    auto* foot = new Label(QStringLiteral("Accepting is remembered for %1 on this PC; the launcher asks again only when these terms change.%2").arg(spec->name, unknownLine),
                           Label::Style::Caption, Theme::Role::Text3);
    foot->setWordWrap(true);
    d->body()->addWidget(foot);

    auto* cancel = new Button(QStringLiteral("Cancel"), Button::Variant::Secondary, Button::Size::Small);
    cancel->setObjectName(QStringLiteral("cancelTerms"));
    QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(cancel);
    auto* accept = new Button(QStringLiteral("Accept and %1").arg(verb), Button::Variant::Primary, Button::Size::Small, QStringLiteral("check"));
    accept->setObjectName(QStringLiteral("acceptTerms"));
    QObject::connect(accept, &Button::clicked, d, [d, &s, window, runnerId, verb, shown = spec->termsKey(), accepted = std::move(accepted)] {
        d->dismiss();
        // exactly the terms this dialog listed: a catalog refresh that changed them meanwhile shows them again
        if (!s.runners.acceptTerms(runnerId, shown)) {
            if (s.runners.spec(runnerId))
                withTerms(window, s, runnerId, verb, accepted);
            return;
        }
        if (accepted)
            accepted();
    });
    d->addButton(accept);
    d->open();
}

QWidget* termsList(const RunnerSpec& spec)
{
    auto* w = new QWidget;
    w->setObjectName(QStringLiteral("runnerTerms-") + spec.id);
    auto* v = new QVBoxLayout(w);
    v->setContentsMargins(0, 0, 0, 0);
    v->setSpacing(2);
    for (const RunnerSpec::Term& term : spec.terms)
        v->addWidget(licenceLink(term, QStringLiteral("%1 \u00B7 %2").arg(term.name, licenceText(term)), Button::Size::Tiny), 0, Qt::AlignLeft);
    return w;
}

QString termsStatus(Services& s, const RunnerSpec& spec)
{
    if (spec.terms.isEmpty())
        return {};
    if (s.runners.termsAccepted(spec.id))
        return QStringLiteral("Accepted on this PC. Each part comes from its author or vendor under the terms above, not from XSEmu.");
    if (s.settings.acceptedRunnerTerms(spec.id).isEmpty())
        return QStringLiteral("Not accepted yet: installing or updating %1 asks first. Each part comes from its author or vendor under the terms above, not from XSEmu.").arg(spec.name);
    return QStringLiteral("Changed since you accepted them: the next install or update of %1 asks again.").arg(spec.name);
}

TermsRow::TermsRow(Services& s, const RunnerSpec& spec)
    : m_s(s)
    , m_id(spec.id)
    , m_state(new Label({}, Label::Style::Small, Theme::Role::Text3))
    , m_full(new QWidget)
    , m_status(new Label({}, Label::Style::Caption, Theme::Role::Text3))
    , m_toggle(new Button({}, Button::Variant::Link, Button::Size::Tiny))
{
    setObjectName(QStringLiteral("runnerTermsRow-") + spec.id);
    auto* v = new QVBoxLayout(this);
    v->setContentsMargins(0, 0, 0, 0);
    v->setSpacing(6);

    auto* line = new QHBoxLayout;
    line->setContentsMargins(0, 0, 0, 0);
    line->setSpacing(6);
    const auto dot = [line] { line->addWidget(new Label(QStringLiteral("\u00B7"), Label::Style::Small, Theme::Role::Text3), 0, Qt::AlignVCenter); };
    const qsizetype parts = spec.terms.size();
    const qsizetype unknown = std::count_if(spec.terms.begin(), spec.terms.end(), [](const RunnerSpec::Term& t) { return t.unknown(); });
    auto* count = new Label(parts == 1 ? QStringLiteral("1 part") : QStringLiteral("%1 parts").arg(parts), Label::Style::Small, Theme::Role::Text2);
    count->setObjectName(QStringLiteral("runnerTermsParts-") + spec.id);
    line->addWidget(count, 0, Qt::AlignVCenter);
    if (unknown) {
        dot();
        auto* u = new Label(unknown == 1 ? QStringLiteral("1 licence unknown") : QStringLiteral("%1 licences unknown").arg(unknown), Label::Style::Small, Theme::Role::Warning);
        u->setObjectName(QStringLiteral("runnerTermsUnknown-") + spec.id);
        u->setToolTip(QStringLiteral("Nobody knows the licence of %1: it comes with none of its own.").arg(unknown == 1 ? QStringLiteral("one part") : QStringLiteral("these parts")));
        line->addWidget(u, 0, Qt::AlignVCenter);
    }
    dot();
    m_state->setObjectName(QStringLiteral("runnerTermsState-") + spec.id);
    line->addWidget(m_state, 0, Qt::AlignVCenter);
    m_toggle->setObjectName(QStringLiteral("runnerTermsToggle-") + spec.id);
    line->addWidget(m_toggle, 0, Qt::AlignVCenter);
    line->addStretch(1);
    v->addLayout(line);

    auto* fv = new QVBoxLayout(m_full);
    fv->setContentsMargins(0, 0, 0, 0);
    fv->setSpacing(6);
    fv->addWidget(termsList(spec));
    m_status->setObjectName(QStringLiteral("runnerTermsStatus-") + spec.id);
    m_status->setWordWrap(true);
    fv->addWidget(m_status);
    m_full->hide();
    v->addWidget(m_full);

    QObject::connect(m_toggle, &Button::clicked, this, [this] { setExpanded(!expanded()); });
    setExpanded(false);
    refresh();
}

void TermsRow::setExpanded(bool expanded)
{
    m_expanded = expanded;
    m_toggle->setText(expanded ? QStringLiteral("Hide terms") : QStringLiteral("Show terms"));
    m_toggle->setIconName(expanded ? QStringLiteral("chevron-up") : QStringLiteral("chevron-down"));
    Motion::reveal(m_full, expanded);
}

void TermsRow::refresh()
{
    const RunnerSpec* spec = Runners::find(m_id);
    if (!spec || spec->terms.isEmpty())
        return;
    const bool accepted = m_s.runners.termsAccepted(m_id);
    const bool changed = !accepted && !m_s.settings.acceptedRunnerTerms(m_id).isEmpty();
    m_state->setText(accepted ? QStringLiteral("Accepted on this PC") : changed ? QStringLiteral("Changed since you accepted them") : QStringLiteral("Not accepted yet"));
    m_state->setRole(changed ? Theme::Role::Warning : Theme::Role::Text3);
    m_status->setText(termsStatus(m_s, *spec));
}

void confirmInstall(QWidget* window, Services& s, const QString& runnerId, std::function<void()> confirmed)
{
    QPointer<QWidget> win = window;
    withTerms(window, s, runnerId, QStringLiteral("continue"), [win, &s, runnerId, confirmed = std::move(confirmed)]() mutable {
        if (win)
            openInstallConfirm(win, s, runnerId, std::move(confirmed));
    });
}

namespace {

void openInstallConfirm(QWidget* window, Services& s, const QString& runnerId, std::function<void()> confirmed)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec)
        return;
    const RunnerManager::Status st = s.runners.status(runnerId);
    const bool build = spec->install == RunnerSpec::Install::BuildFromSource;
    const bool update = st.state == RunnerManager::State::UpdateAvailable;
    // what install() will take, also when a failed copy is being repaired: the dialog names it
    const bool newer = !st.updateVersion.isEmpty();
    const bool repair = !newer && !st.repairVersion.isEmpty();
    const bool upstream = st.updateFromUpstream;
    const QString target = newer ? st.updateVersion : repair ? st.repairVersion : spec->pinnedVersion();
    auto* d = new Dialog(window, 520);
    d->setIcon(QStringLiteral("download"), int(Theme::Tone::Accent));
    d->setTitle(QStringLiteral("%1 %2?").arg(update ? QStringLiteral("Update") : QStringLiteral("Install"), spec->name));
    auto* lead = new Label(spec->custom ? QStringLiteral("This project and its dependencies can run code during the build. Continue only if you trust the pinned source.")
                                       : build ? (newer ? QStringLiteral("XSEmu Launcher fetches the newer source and builds it on this PC; the copy you have keeps working until that finishes.")
                                               : repair ? QStringLiteral("XSEmu Launcher builds the version you have again on this PC; what is left of it keeps working until that finishes.")
                                                        : spec->buildsFromArchive() ? QStringLiteral("XSEmu Launcher downloads the pinned source archive, checks it against its SHA-256 and only then builds it on this PC.")
                                                                             : QStringLiteral("XSEmu Launcher downloads the pinned source and builds it on this PC."))
                                               : (newer ? QStringLiteral("XSEmu Launcher downloads the newer release and checks it before it replaces the copy you have.")
                                                  : repair ? QStringLiteral("XSEmu Launcher downloads the version you have again and checks it before it replaces what is left.")
                                                           : QStringLiteral("XSEmu Launcher downloads the pinned release and checks it against its SHA-256 before anything runs.")),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    d->body()->addSpacing(14);

    auto* table = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    auto* g = new QGridLayout(table);
    g->setContentsMargins(14, 12, 14, 12);
    g->setHorizontalSpacing(16);
    g->setVerticalSpacing(8);
    const RunnerUpdate::Entry known = s.runners.updates().entry(runnerId);
    const bool fromMirror = upstream && !known.from.isEmpty();
    const QString source = fromMirror ? QStringLiteral("%1 (mirror)").arg(known.from) : sourceLine(*spec);
    QList<QPair<QString, QString>> rows{{QStringLiteral("Source"), source},
                                        {QStringLiteral("%1 %2").arg(newer ? QStringLiteral("New") : repair ? QStringLiteral("Installed") : QStringLiteral("Pinned"),
                                                                     spec->buildsFromArchive() ? QStringLiteral("source") : build ? QStringLiteral("commit") : QStringLiteral("release")),
                                         target},
                                        {QStringLiteral("Licence"), spec->custom ? QStringLiteral("See the source repository") : spec->licence}};
    // an unverified update has nothing to check a copy against, so it comes only from where it was found
    if (!spec->mirrors.isEmpty() && (!upstream || st.updateVerified)) {
        QStringList mirrors;
        for (const RunnerSpec& home : spec->homes().mid(1))
            mirrors << home.sourceLabel();
        rows.insert(1, qMakePair(QStringLiteral("Mirrors"), mirrors.join(QLatin1Char('\n'))));
    }
    if (build)
        rows << qMakePair(QStringLiteral("Build time"), QStringLiteral("Not measured yet"));
    else if (upstream || repair)
        rows << qMakePair(QStringLiteral("Integrity"), (upstream ? st.updateVerified : st.repairVerified)
                                                         ? QStringLiteral("Verified \u00B7 the release publishes its SHA-256")
                                                         : upstream && !known.from.isEmpty() ? QStringLiteral("Unverified \u00B7 found on a mirror, which cannot set a pin")
                                                                                              : QStringLiteral("Unverified \u00B7 no SHA-256 published"));
    else
        rows << qMakePair(QStringLiteral("SHA-256"), spec->assetSha256.left(16) + QStringLiteral("\u2026"));
    rows << qMakePair(QStringLiteral("Installs to"), QDir::toNativeSeparators(spec->dataDir()));
    for (int i = 0; i < rows.size(); ++i) {
        g->addWidget(new Label(rows[i].first, Label::Style::Small, Theme::Role::Text3), i, 0);
        if (i == 0 && !fromMirror && !spec->source.url.isEmpty()) {
            QWidget* link = sourceLink(*spec, source);
            link->setObjectName(QStringLiteral("installSource"));
            g->addWidget(link, i, 1, Qt::AlignRight);
            continue;
        }
        const bool code = rows[i].first != QLatin1String("Licence") && rows[i].first != QLatin1String("Build time") && rows[i].first != QLatin1String("Integrity");
        auto* v = new Label(rows[i].second, code ? Label::Style::Mono : Label::Style::Small, Theme::Role::Text);
        v->setTextInteractionFlags(Qt::TextSelectableByMouse);
        if (i == 0)
            v->setObjectName(QStringLiteral("installSource"));
        g->addWidget(v, i, 1, Qt::AlignRight);
    }
    d->body()->addWidget(table);
    if ((upstream && !st.updateVerified) || (repair && !st.repairVerified)) {
        d->body()->addSpacing(10);
        d->body()->addWidget(new InfoNote(QStringLiteral("This release publishes no SHA-256, so the download cannot be checked against the publisher's hash. "
                                                         "XSEmu Launcher still keeps your working copy until the new one is unpacked and its program is found."),
                                          Theme::Tone::Warning, QStringLiteral("warning")));
    }

    const HardwareInfo& hw = s.hardware.info();
    const Runners::Recommendation rec = recommendation(s);
    const RunnerSpec::Vendor have = hw.gpuVendorId == Runners::kVendorAmd ? RunnerSpec::Vendor::Amd
                                    : hw.gpuVendorId == Runners::kVendorNvidia ? RunnerSpec::Vendor::Nvidia
                                                                               : RunnerSpec::Vendor::Any;
    if (spec->recommendFor != RunnerSpec::Vendor::Any && spec->recommendFor != have) {
        const RunnerSpec* better = Runners::find(rec.runnerId);
        const QString vendor = spec->recommendFor == RunnerSpec::Vendor::Amd ? QStringLiteral("AMD") : QStringLiteral("NVIDIA");
        d->body()->addSpacing(12);
        d->body()->addWidget(new InfoNote(better ? QStringLiteral("This runner is tuned for %1 GPUs. This PC has %2, so %3 is the better fit.").arg(vendor, hw.gpuNameOrUnknown(), better->name)
                                                 : QStringLiteral("This runner is tuned for %1 GPUs, and this PC has %2.").arg(vendor, hw.gpuNameOrUnknown()),
                                          Theme::Tone::Warning, QStringLiteral("warning")));
    }
    if (!spec->disclaimer.isEmpty()) {
        d->body()->addSpacing(10);
        auto* disclaimer = new InfoNote(spec->disclaimer, Theme::Tone::Warning, QStringLiteral("warning"));
        disclaimer->setObjectName(QStringLiteral("installDisclaimer"));
        disclaimer->setSizePolicy(QSizePolicy::Preferred, QSizePolicy::Minimum);
        d->body()->addWidget(disclaimer);
    }
    for (const QString& note : {build ? spec->buildNote : QString(), spec->note}) {
        if (note.isEmpty())
            continue;
        d->body()->addSpacing(10);
        auto* l = new Label(note, Label::Style::Caption, Theme::Role::Text3);
        l->setWordWrap(true);
        d->body()->addWidget(l);
    }
    auto* cancel = new Button(QStringLiteral("Cancel"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(cancel);
    auto* go = new Button(build ? QStringLiteral("Build and install") : QStringLiteral("Download and install"), Button::Variant::Primary, Button::Size::Small, QStringLiteral("download"));
    go->setObjectName(QStringLiteral("confirmInstall"));
    QObject::connect(go, &Button::clicked, d, [d, &s, runnerId, st, lead, confirmed = std::move(confirmed)] {
        // exactly the version this dialog showed: a check that found something else meanwhile refuses,
        // rather than installing a release the person never saw. confirmed() runs as the install starts.
        QString error;
        if (!s.runners.installConfirmed(runnerId, st, &error, confirmed)) {
            lead->setText(error);
            lead->setRole(Theme::Role::Danger);
            return;
        }
        d->dismiss();
    });
    d->addButton(go);
    d->open();
}

// One version in the picker: what it is, when it was published, what the launcher knows about it, and
// the button that installs exactly it.
QWidget* versionRow(Services& s, const RunnerSpec& spec, const RunnerUpdate::Entry& version,
                    const RunnerManager::Status& st, QWidget* window, std::function<void()> starting)
{
    const QString label = version.version();
    auto* row = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    row->setObjectName(QStringLiteral("version-%1-%2").arg(spec.id, label));
    auto* h = new QHBoxLayout(row);
    h->setContentsMargins(14, 10, 12, 10);
    h->setSpacing(12);

    auto* text = new QVBoxLayout;
    text->setSpacing(3);
    auto* title = new QHBoxLayout;
    title->setSpacing(8);
    title->addWidget(new Label(label, Label::Style::SmallStrong));
    // a source entry is "commit 1a2b3c4" while the record holds the bare sha: compare what is shown
    const bool installed = label == versionLabel(spec, st.installedVersion);
    const bool pinned = !spec.custom && label == versionLabel(spec, spec.pinnedVersion());
    if (installed) {
        auto* b = new Badge(QStringLiteral("Installed"), Theme::Tone::Success);
        b->setDotVisible(false);
        title->addWidget(b);
    }
    if (pinned) {
        auto* b = new Badge(QStringLiteral("Pinned"), Theme::Tone::Neutral);
        b->setDotVisible(false);
        b->setToolTip(QStringLiteral("What a fresh install of this launcher takes."));
        title->addWidget(b);
    }
    if (version.prerelease) {
        auto* b = new Badge(QStringLiteral("Pre-release"), Theme::Tone::Neutral, Badge::Kind::Outline);
        title->addWidget(b);
    }
    if (!pinned && !version.verified()) {
        auto* b = new Badge(QStringLiteral("Unverified"), Theme::Tone::Warning, Badge::Kind::Outline);
        b->setToolTip(QStringLiteral("This release publishes no SHA-256, so the download cannot be checked against the publisher's hash."));
        title->addWidget(b);
    }
    title->addStretch(1);
    text->addLayout(title);
    QStringList meta;
    if (!version.tag.isEmpty() && version.kind == RunnerUpdate::Kind::Commit)
        meta << version.tag;
    if (version.publishedAt.isValid())
        meta << QLocale().toString(version.publishedAt.toLocalTime().date(), QStringLiteral("d MMM yyyy"));
    if (version.kind == RunnerUpdate::Kind::Release)
        meta << version.assetName;
    if (!meta.isEmpty())
        text->addWidget(new Label(meta.join(QStringLiteral(" \u00B7 ")), Label::Style::Caption, Theme::Role::Text3));
    h->addLayout(text, 1);

    auto* go = new Button(installed ? QStringLiteral("Reinstall") : QStringLiteral("Install"), Button::Variant::Secondary, Button::Size::Small);
    go->setObjectName(QStringLiteral("versionInstall-%1-%2").arg(spec.id, label));
    const QString busy = s.runners.busyId();
    if (!busy.isEmpty()) {
        go->setEnabled(false);
        go->setToolTip(QStringLiteral("Wait for the install that is running."));
    }
    QObject::connect(go, &Button::clicked, row, [&s, window, id = spec.id, version, starting] {
        withTerms(window, s, id, QStringLiteral("continue"), [&s, window, id, version, starting] { confirmVersion(window, s, id, version, starting); });
    });
    h->addWidget(go, 0, Qt::AlignVCenter);
    return row;
}

} // namespace

void openVersionPicker(QWidget* window, Services& s, const QString& runnerId)
{
    const RunnerSpec* found = s.runners.spec(runnerId);
    // a custom runner stays at the commit it was imported at, and one shared with no repository (on
    // Fluxer, Discord, a website) has no forge to list versions: its pin moves with the runner list
    if (!found || found->shipsWithLauncher() || found->custom || !RunnerUpdate::canAsk(*found))
        return;
    const RunnerSpec spec = *found;
    // "GitHub", or the forge its repository is on, at the start of a sentence
    QString forge = spec.forgeName();
    forge[0] = forge.at(0).toUpper();
    const bool build = spec.install == RunnerSpec::Install::BuildFromSource;
    RunnerUpdate& updates = s.runners.updates();

    auto* d = new Dialog(window, 620);
    d->setObjectName(QStringLiteral("versionPicker"));
    d->setIcon(QStringLiteral("refresh"), int(Theme::Tone::Accent));
    d->setTitle(QStringLiteral("Versions of %1").arg(spec.name));
    auto* lead = new Label(build ? QStringLiteral("%1 lists these commits of %2, newest first. Building one takes as long as a first install, and the copy you have keeps working until it finishes.").arg(forge, spec.sourceLabel())
                                 : QStringLiteral("%1 lists these releases of %2, newest first. The one you pick is downloaded and checked before it replaces the copy you have, which is kept for rollback.").arg(forge, spec.sourceLabel()),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    d->body()->addSpacing(6);
    auto* note = new Label({}, Label::Style::Caption, Theme::Role::Text3);
    note->setObjectName(QStringLiteral("versionPickerNote"));
    note->setWordWrap(true);
    d->body()->addWidget(note);
    d->body()->addSpacing(12);
    auto* list = new QVBoxLayout;
    list->setSpacing(8);
    d->body()->addLayout(list);

    auto* close = new Button(QStringLiteral("Close"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(close, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(close);
    auto* refresh = new Button(QStringLiteral("Refresh"), Button::Variant::Secondary, Button::Size::Small, QStringLiteral("refresh"));
    refresh->setObjectName(QStringLiteral("versionPickerRefresh"));
    QObject::connect(refresh, &Button::clicked, d, [&updates, spec] { updates.fetchVersions(spec); });
    d->addButton(refresh, true);

    auto rebuild = [&s, d, list, note, refresh, window, runnerId, spec, forge] {
        while (QLayoutItem* item = list->takeAt(0)) {
            if (QWidget* w = item->widget())
                w->deleteLater();
            delete item;
        }
        const RunnerUpdate& answers = s.runners.updates();
        const RunnerManager::Status st = s.runners.status(runnerId);
        const QList<RunnerUpdate::Entry> versions = answers.versions(runnerId);
        const QString error = answers.versionsError(runnerId);
        const bool fetching = answers.versionsFetching(runnerId);
        if (versions.isEmpty()) {
            auto* empty = new Label(fetching ? QStringLiteral("Asking %1\u2026").arg(spec.forgeName())
                                             : error.isEmpty() ? QStringLiteral("%1 lists no versions of this runner that this launcher can install.").arg(forge)
                                                               : QStringLiteral("Couldn't list the versions: %1.").arg(error),
                                    Label::Style::Small, error.isEmpty() ? Theme::Role::Text3 : Theme::Role::Danger);
            empty->setObjectName(QStringLiteral("versionPickerEmpty"));
            empty->setWordWrap(true);
            list->addWidget(empty);
        }
        for (const RunnerUpdate::Entry& version : versions) {
            if (!version.version().isEmpty())
                list->addWidget(versionRow(s, spec, version, st, window, [d] { d->dismiss(); }));
        }
        QStringList parts;
        if (answers.versionsFetched(runnerId))
            parts << QStringLiteral("Asked %1 %2").arg(spec.forgeName(), Format::ago(answers.versionsFetchedAt(runnerId)));
        if (fetching)
            parts << QStringLiteral("asking again\u2026");
        else if (!error.isEmpty() && !versions.isEmpty())
            parts << QStringLiteral("couldn't refresh: %1").arg(error);
        note->setText(parts.join(QStringLiteral(" \u00B7 ")));
        note->setRole(error.isEmpty() ? Theme::Role::Text3 : Theme::Role::Danger);
        refresh->setEnabled(!fetching);
    };
    QObject::connect(&updates, &RunnerUpdate::versionsChanged, d, [rebuild, runnerId](const QString& id) {
        if (id == runnerId)
            rebuild();
    });
    QObject::connect(&s.runners, &RunnerManager::stateChanged, d, [rebuild, runnerId](const QString& id) {
        if (id == runnerId)
            rebuild();
    });
    rebuild();
    d->open();
    // a deliberate look asks its forge again unless the list is fresh; the cached one shows meanwhile
    if (!updates.versionsFetched(runnerId)
        || updates.versionsFetchedAt(runnerId).secsTo(QDateTime::currentDateTimeUtc()) > 10 * 60)
        updates.fetchVersions(spec);
}

void confirmVersion(QWidget* window, Services& s, const QString& runnerId, const RunnerUpdate::Entry& version, std::function<void()> starting)
{
    const RunnerSpec* found = s.runners.spec(runnerId);
    if (!found || version.version().isEmpty())
        return;
    const RunnerSpec spec = *found;
    const RunnerManager::Status st = s.runners.status(runnerId);
    const bool build = spec.install == RunnerSpec::Install::BuildFromSource;
    const bool release = version.kind == RunnerUpdate::Kind::Release;
    const QString label = versionLabel(spec, version.version());
    const QString have = versionLabel(spec, st.installedVersion);
    const bool older = release && !st.installedVersion.isEmpty() && RunnerUpdate::isNewerTag(st.installedVersion, version.tag);

    auto* d = new Dialog(window, 520);
    d->setObjectName(QStringLiteral("confirmVersion"));
    d->setIcon(QStringLiteral("download"), int(Theme::Tone::Accent));
    d->setTitle(QStringLiteral("Install %1 of %2?").arg(label, spec.name));
    auto* lead = new Label(build ? QStringLiteral("XSEmu Launcher fetches this commit and builds it on this PC. The copy you have keeps working until the build finishes, and is kept for rollback.")
                                 : QStringLiteral("XSEmu Launcher downloads this release and checks it before it replaces the copy you have. That copy is kept, so you can roll back if it does not work."),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    d->body()->addSpacing(14);

    auto* table = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    auto* g = new QGridLayout(table);
    g->setContentsMargins(14, 12, 14, 12);
    g->setHorizontalSpacing(16);
    g->setVerticalSpacing(8);
    const QList<QPair<QString, QString>> rows{{QStringLiteral("Source"), version.from.isEmpty() ? sourceLine(spec) : QStringLiteral("%1 (mirror)").arg(version.from)},
                                              {QStringLiteral("Version"), label},
                                              {QStringLiteral("Integrity"), !version.from.isEmpty() && !version.verified() ? QStringLiteral("Unverified \u00B7 found on a mirror, which cannot set a pin")
                                                                            : build                                      ? QStringLiteral("The commit id is its own check")
                                                                            : version.verified()                         ? QStringLiteral("Verified \u00B7 the release publishes its SHA-256")
                                                                                                                         : QStringLiteral("Unverified \u00B7 no SHA-256 published")},
                                              {QStringLiteral("Installed now"), have.isEmpty() ? QStringLiteral("Nothing yet") : have},
                                              {QStringLiteral("Licence"), spec.custom ? QStringLiteral("See the source repository") : spec.licence},
                                              {QStringLiteral("Installs to"), QDir::toNativeSeparators(spec.dataDir())}};
    for (int i = 0; i < rows.size(); ++i) {
        g->addWidget(new Label(rows[i].first, Label::Style::Small, Theme::Role::Text3), i, 0);
        if (i == 0 && version.from.isEmpty() && !spec.source.url.isEmpty()) {
            g->addWidget(sourceLink(spec, rows[i].second), i, 1, Qt::AlignRight);
            continue;
        }
        const bool code = rows[i].first == QLatin1String("Version") || rows[i].first == QLatin1String("Source") || rows[i].first == QLatin1String("Installed now");
        auto* v = new Label(rows[i].second, code ? Label::Style::Mono : Label::Style::Small, Theme::Role::Text);
        v->setTextInteractionFlags(Qt::TextSelectableByMouse);
        g->addWidget(v, i, 1, Qt::AlignRight);
    }
    d->body()->addWidget(table);
    if (older) {
        d->body()->addSpacing(10);
        d->body()->addWidget(new InfoNote(QStringLiteral("%1 is older than %2, which is installed now. Installing it is allowed, and Roll back on the runner's card returns to %2.")
                                              .arg(label, have),
                                          Theme::Tone::Warning, QStringLiteral("warning")));
    }
    if (release && !version.verified()) {
        d->body()->addSpacing(10);
        d->body()->addWidget(new InfoNote(QStringLiteral("This release publishes no SHA-256, so the download cannot be checked against the publisher's hash. "
                                                         "XSEmu Launcher still keeps your working copy until the new one is unpacked and its program is found."),
                                          Theme::Tone::Warning, QStringLiteral("warning")));
    }

    auto* cancel = new Button(QStringLiteral("Cancel"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(cancel);
    auto* go = new Button(build ? QStringLiteral("Build and install") : QStringLiteral("Download and install"), Button::Variant::Primary, Button::Size::Small, QStringLiteral("download"));
    go->setObjectName(QStringLiteral("confirmVersionInstall"));
    QObject::connect(go, &Button::clicked, d, [d, &s, runnerId, version, lead, starting = std::move(starting)] {
        // exactly the version these rows showed: the entry carries its own asset, digest and commit
        QString error;
        if (!s.runners.installChosen(runnerId, version, &error)) {
            lead->setText(error);
            lead->setRole(Theme::Role::Danger);
            return;
        }
        d->dismiss();
        if (starting)
            starting();
    });
    d->addButton(go);
    d->open();
}

void changeLocation(QWidget* window, Services& s, const QString& runnerId, const QString& proposed)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec || spec->shipsWithLauncher())
        return;
    const RunnerManager::State state = s.runners.status(runnerId).state;
    const bool installed = state == RunnerManager::State::Installed || state == RunnerManager::State::UpdateAvailable;
    const bool build = spec->install == RunnerSpec::Install::BuildFromSource;
    auto folder = std::make_shared<QString>(proposed);

    auto* d = new Dialog(window, 540);
    d->setObjectName(QStringLiteral("changeLocation"));
    d->setIcon(QStringLiteral("folder"), int(Theme::Tone::Accent));
    d->setTitle(QStringLiteral("Change where %1 is kept").arg(spec->name));
    auto* lead = new Label(build ? QStringLiteral("Its source checkout, build folder, program, data and shader cache go into a %1 folder in the place you pick. The Rust toolchain stays in the Runners folder.").arg(spec->id)
                                 : QStringLiteral("Its program, data and shader cache go into a %1 folder in the place you pick.").arg(spec->id),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    d->body()->addSpacing(14);

    auto* table = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    auto* g = new QGridLayout(table);
    g->setContentsMargins(14, 12, 14, 12);
    g->setHorizontalSpacing(16);
    g->setVerticalSpacing(8);
    auto addRow = [g](int row, const QString& name, QWidget* value) {
        g->addWidget(new Label(name, Label::Style::Small, Theme::Role::Text3), row, 0, Qt::AlignLeft | Qt::AlignVCenter);
        g->addWidget(value, row, 1, Qt::AlignRight | Qt::AlignVCenter);
    };
    auto* now = new Label(QDir::toNativeSeparators(spec->dataDir()), Label::Style::Mono, Theme::Role::Text);
    now->setTextInteractionFlags(Qt::TextSelectableByMouse);
    addRow(0, QStringLiteral("Now"), now);
    auto* next = new Label({}, Label::Style::Mono, Theme::Role::Text);
    next->setObjectName(QStringLiteral("locationTarget"));
    next->setTextInteractionFlags(Qt::TextSelectableByMouse);
    addRow(1, QStringLiteral("Moves to"), next);
    auto* free = new Label({}, Label::Style::Small, Theme::Role::Text);
    free->setObjectName(QStringLiteral("locationFree"));
    addRow(2, QStringLiteral("Free there"), free);
    d->body()->addWidget(table);

    auto* browseRow = new QHBoxLayout;
    browseRow->setContentsMargins(0, 10, 0, 0);
    auto* browse = new Button(QStringLiteral("Choose folder..."), Button::Variant::Secondary, Button::Size::Small, QStringLiteral("folder"));
    browse->setObjectName(QStringLiteral("locationBrowse"));
    browseRow->addWidget(browse);
    browseRow->addStretch(1);
    d->body()->addLayout(browseRow);

    auto* low = new InfoNote({}, Theme::Tone::Warning, QStringLiteral("warning"));
    low->setObjectName(QStringLiteral("locationLowSpace"));
    d->body()->addSpacing(10);
    d->body()->addWidget(low);

    ChoiceCard* move = nullptr;
    ChoiceCard* rebuild = nullptr;
    if (installed) {
        d->body()->addSpacing(12);
        move = new ChoiceCard(QStringLiteral("Move"), QStringLiteral("Copies its files there, checks the sizes and the program, then deletes the old folder."),
                              QStringLiteral("Nothing is built again; on the same drive it takes a moment."), QStringLiteral("RECOMMENDED"));
        move->setObjectName(QStringLiteral("locationMove"));
        rebuild = new ChoiceCard(QStringLiteral("Rebuild there"),
                                 build ? QStringLiteral("Installs the runner again in the new folder, then deletes the old one.")
                                       : QStringLiteral("Downloads the release again into the new folder, then deletes the old one."),
                                 QStringLiteral("If that fails, %1 keeps running from where it is now.").arg(spec->name));
        rebuild->setObjectName(QStringLiteral("locationRebuild"));
        auto* group = new QButtonGroup(d);
        group->setExclusive(true);
        for (ChoiceCard* c : {move, rebuild}) {
            c->setCheckable(true);
            group->addButton(c);
            d->body()->addWidget(c);
            d->body()->addSpacing(8);
        }
        move->setChecked(true);
    }

    const QString busy = s.runners.busyReason(runnerId);
    auto* why = new InfoNote(busy, Theme::Tone::Danger, QStringLiteral("warning"));
    why->setObjectName(QStringLiteral("locationBusy"));
    why->setVisible(!busy.isEmpty());
    d->body()->addSpacing(10);
    d->body()->addWidget(why);

    auto* cancel = new Button(QStringLiteral("Cancel"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(cancel);
    auto* go = new Button(installed ? QStringLiteral("Move") : QStringLiteral("Use this folder"), Button::Variant::Primary, Button::Size::Small, QStringLiteral("folder"));
    go->setObjectName(QStringLiteral("locationConfirm"));
    d->addButton(go);

    const auto refresh = [spec, folder, next, free, low, go, rebuild, busy, installed] {
        const bool chosen = !folder->isEmpty();
        next->setText(chosen ? QDir::toNativeSeparators(QDir::cleanPath(QDir(*folder).filePath(spec->id))) : QStringLiteral("Choose a folder"));
        next->setRole(chosen ? Theme::Role::Text : Theme::Role::Text3);
        const DiskSpace::Check space = DiskSpace::checkRunnerFolder(chosen ? *folder : spec->dataDir());
        free->setText(space.freeBytes < 0 ? QStringLiteral("Unknown") : QStringLiteral("%1 on %2").arg(Format::bytes(space.freeBytes), space.drive));
        free->setRole(space.low ? Theme::Role::Warning : Theme::Role::Text);
        low->setText(space.text);
        low->setVisible(space.low);
        if (installed)
            go->setText(rebuild->isChecked() ? QStringLiteral("Rebuild there") : QStringLiteral("Move"));
        go->setEnabled(chosen && busy.isEmpty());
    };
    refresh();
    if (s.settings.runnerLocations().contains(runnerId)) {
        // moved somewhere else before: back to the Runners folder in one click
        auto* home = new Button(QStringLiteral("Use the Runners folder"), Button::Variant::Ghost, Button::Size::Small);
        QObject::connect(home, &Button::clicked, d, [folder, refresh] {
            *folder = Paths::runnersDir();
            refresh();
        });
        d->addButton(home, true);
    }
    if (rebuild) {
        QObject::connect(move, &QAbstractButton::toggled, d, refresh);
        QObject::connect(rebuild, &QAbstractButton::toggled, d, refresh);
    }
    QObject::connect(browse, &Button::clicked, d, [d, spec, folder, refresh] {
        const QString dir = QFileDialog::getExistingDirectory(d->window(), QStringLiteral("Choose where to keep %1").arg(spec->name),
                                                              folder->isEmpty() ? QFileInfo(spec->dataDir()).path() : *folder);
        if (dir.isEmpty())
            return;
        *folder = dir;
        refresh();
    });
    QObject::connect(go, &Button::clicked, d, [d, &s, runnerId, folder, rebuild, why, window] {
        const auto how = rebuild && rebuild->isChecked() ? RunnerManager::Relocation::Rebuild : RunnerManager::Relocation::Move;
        const QPointer<Dialog> dialog = d;
        const auto relocate = [dialog, &s, runnerId, folder, how, why] {
            if (!dialog)
                return;
            QString error;
            if (!s.runners.relocate(runnerId, *folder, how, &error)) {
                why->setText(error);
                why->show();
                return;
            }
            dialog->dismiss();
        };
        // a rebuild downloads the runner again, so its terms come first; a move copies what is there
        if (how == RunnerManager::Relocation::Rebuild)
            withTerms(window, s, runnerId, QStringLiteral("rebuild"), relocate);
        else
            relocate();
    });
    d->open();
}

bool removeCustomRunner(Services& s, const QString& runnerId, QString* error)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec || !spec->custom) {
        if (error)
            *error = QStringLiteral("Only a runner you added yourself can be removed.");
        return false;
    }
    // a default that named it goes to the runner this PC is recommended, or to none
    return s.runners.removeCustomRunner(runnerId, recommendation(s).runnerId, error);
}

void confirmRemoveCustomRunner(QWidget* window, Services& s, const QString& runnerId)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec || !spec->custom)
        return;
    // the dialog outlives this call, and the runner may be erased by the time its button is clicked
    const QString id = runnerId;
    using S = RunnerManager::State;
    const S state = s.runners.status(id).state;
    if (state != S::Installed && state != S::UpdateAvailable) {
        // its files are gone or never arrived: there is nothing to lose by forgetting it, so no question
        QString error;
        removeCustomRunner(s, id, &error);
        return;
    }
    auto* d = new Dialog(window, 540);
    d->setObjectName(QStringLiteral("removeCustomRunner"));
    d->setIcon(QStringLiteral("trash"), int(Theme::Tone::Warning));
    d->setTitle(QStringLiteral("Remove %1?").arg(spec->name));
    auto* lead = new Label(QStringLiteral("XSEmu Launcher stops listing it, and games that chose it run with the default runner again, "
                                          "which is the one recommended for this PC. Its files stay where they are: nothing on disk "
                                          "is deleted or moved, so you can add it again from its repository."),
                           Label::Style::Small, Theme::Role::Text2);
    lead->setWordWrap(true);
    d->body()->addWidget(lead);
    d->body()->addSpacing(14);
    auto* table = new Card(Card::Kind::Sunken, Metrics::RadiusLg);
    auto* g = new QGridLayout(table);
    g->setContentsMargins(14, 12, 14, 12);
    g->setHorizontalSpacing(16);
    g->setVerticalSpacing(8);
    auto addRow = [g](int row, const QString& name, const QString& value) {
        g->addWidget(new Label(name, Label::Style::Small, Theme::Role::Text3), row, 0);
        auto* v = new Label(value, Label::Style::Mono, Theme::Role::Text);
        v->setTextInteractionFlags(Qt::TextSelectableByMouse);
        g->addWidget(v, row, 1, Qt::AlignRight);
    };
    addRow(0, QStringLiteral("Source"), spec->sourceLabel());
    addRow(1, QStringLiteral("Installed"), s.runners.status(id).installedVersion.left(7));
    d->body()->addWidget(table);
    auto* cancel = new Button(QStringLiteral("Cancel"), Button::Variant::Secondary, Button::Size::Small);
    QObject::connect(cancel, &Button::clicked, d, &Dialog::dismiss);
    d->addButton(cancel);
    auto* go = new Button(QStringLiteral("Remove"), Button::Variant::Danger, Button::Size::Small, QStringLiteral("trash"));
    go->setObjectName(QStringLiteral("confirmRemoveCustomRunner"));
    QObject::connect(go, &Button::clicked, d, [d, &s, id] {
        d->dismiss();
        QString error;
        removeCustomRunner(s, id, &error);
    });
    d->addButton(go);
    d->open();
}

void locateCustomRunner(QWidget* window, Services& s, const QString& runnerId)
{
    const RunnerSpec* spec = s.runners.spec(runnerId);
    if (!spec || !spec->custom)
        return;
    const QString id = runnerId;
    const QString start = QFileInfo(spec->dataDir()).absolutePath();
    const QString folder = QFileDialog::getExistingDirectory(window, QStringLiteral("Find %1's folder").arg(spec->name),
                                                             QFileInfo::exists(start) ? start : QDir::homePath());
    if (folder.isEmpty())
        return;
    // a refusal reaches the card as a note, through RunnerManager::relocated
    s.runners.locate(id, folder);
}

}
