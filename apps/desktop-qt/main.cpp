#ifdef _WIN32
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <wincred.h>
#include <bcrypt.h>
#else
#include <libsecret/secret.h>
#include <sys/stat.h>
#include <sys/random.h>
#endif
#include <QCryptographicHash>
#include "thematrix.hpp"
#include <QGuiApplication>
#include <QIcon>
#include <QFontDatabase>
#include <QScreen>
#include <QAbstractListModel>
#include <QQmlPropertyMap>
#include <QElapsedTimer>
#include <QEventLoop>
#include <QPersistentModelIndex>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQmlError>
#include <QQuickItem>
#include <QQuickWindow>
#include <QQuickStyle>
#include <QThread>
#include <QTimer>
#include <QStandardPaths>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonDocument>
#include <QJsonObject>
#include <QJsonArray>
#include <QUrl>
#include <QSet>
#include <QStringList>
#include <QDateTime>
#include <QSaveFile>
#include <QDebug>
#include <cerrno>
#include <memory>
#include <optional>
#include <stdexcept>

using namespace thematrix;
static QJsonValue parse(const std::string &s) {
    // Qt's document parser accepts arrays/objects only; wrap scalar results.
    QJsonParseError err;
    auto doc = QJsonDocument::fromJson(QByteArray("[") + QByteArray::fromStdString(s) + "]", &err);
    if (err.error != QJsonParseError::NoError || doc.array().size() != 1)
        throw std::runtime_error("Invalid SDK response");
    return doc.array().at(0);
}
static QVariantMap record(const std::string &s) { return parse(s).toObject().toVariantMap(); }
static QVariantList list(const std::string &s) { return parse(s).toArray().toVariantList(); }
static void require(bool yes, const char *message) { if (!yes) throw std::runtime_error(message); }
#ifdef _WIN32
// Credential Manager protects the 32-byte key for the current Windows user.
// A missing credential for an existing profile is an error, never a reason
// to silently regenerate an identity. SDK profile locks are already held.
static QString credentialName(const QString &root) {
    const auto canonical=QFileInfo(root).canonicalFilePath();
    require(!canonical.isEmpty(),"Cannot resolve private Windows profile");
    const auto digest=QCryptographicHash::hash(QDir::cleanPath(canonical).toCaseFolded().toUtf8(),QCryptographicHash::Sha256).toHex();
    return QStringLiteral("TheMatrix.QtDesktop.Profile/")+QString::fromLatin1(digest);
}
static QByteArray profileKey(const QString &root) {
    auto name=credentialName(root).toStdWString();
    PCREDENTIALW saved=nullptr;
    if (CredReadW(name.c_str(),CRED_TYPE_GENERIC,0,&saved)) {
        const bool valid=saved && saved->CredentialBlobSize==32 && saved->CredentialBlob;
        QByteArray key;
        if (valid) key=QByteArray(reinterpret_cast<const char*>(saved->CredentialBlob),32);
        if (saved) {
            if (saved->CredentialBlob) SecureZeroMemory(saved->CredentialBlob,saved->CredentialBlobSize);
            CredFree(saved);
        }
        require(valid,"Invalid protected Windows profile key");
        return key;
    }
    require(GetLastError()==ERROR_NOT_FOUND,"Cannot read Windows Credential Manager");
    require(!QFileInfo::exists(root+"/state/mobile-identity-v1.bin"),"Protected identity exists but its Windows credential is missing");
    QByteArray key(32,'\0');
    if (BCryptGenRandom(nullptr,reinterpret_cast<PUCHAR>(key.data()),ULONG(key.size()),BCRYPT_USE_SYSTEM_PREFERRED_RNG)!=0) {
        key.fill('\0');
        throw std::runtime_error("Windows OS randomness unavailable");
    }
    CREDENTIALW credential{};
    credential.Type=CRED_TYPE_GENERIC;
    credential.TargetName=name.data();
    credential.CredentialBlobSize=DWORD(key.size());
    credential.CredentialBlob=reinterpret_cast<LPBYTE>(key.data());
    credential.Persist=CRED_PERSIST_LOCAL_MACHINE; // current user, this computer
    if (!CredWriteW(&credential,0)) {
        key.fill('\0');
        throw std::runtime_error("Cannot save protected key in Windows Credential Manager");
    }
    return key;
}
#else
static const SecretSchema schema = {
    "org.thematrix.QtDesktop.Profile", SECRET_SCHEMA_NONE,
    {{"profile", SECRET_SCHEMA_ATTRIBUTE_STRING}, {nullptr, SECRET_SCHEMA_ATTRIBUTE_STRING}}
};
static QByteArray profileKey(const QString &root) {
    auto id = root.toUtf8();
    GError *err = nullptr;
    gchar *saved = secret_password_lookup_sync(&schema, nullptr, &err, "profile", id.constData(), nullptr);
    if (err) { g_error_free(err); if (saved) secret_password_free(saved); throw std::runtime_error("Unlock the desktop Secret Service keyring"); }
    if (saved) {
        QByteArray encoded(saved);
        secret_password_free(saved);
        auto key = QByteArray::fromHex(encoded);
        encoded.fill('\0');
        require(key.size() == 32, "Invalid protected profile key");
        return key;
    }
    require(!QFileInfo::exists(root + "/state/mobile-identity-v1.bin"), "Protected identity exists but its keyring entry is missing");
    QByteArray key(32, '\0');
    qsizetype done = 0;
    while (done < key.size()) {
        auto count = getrandom(key.data() + done, size_t(key.size() - done), 0);
        if (count < 0 && errno == EINTR) continue;
        require(count > 0, "OS randomness unavailable");
        done += count;
    }
    auto encoded = key.toHex();
    gboolean ok = secret_password_store_sync(&schema, SECRET_COLLECTION_DEFAULT,
        "TheMatrix Qt Desktop profile", encoded.constData(), nullptr, &err,
        "profile", id.constData(), nullptr);
    encoded.fill('\0');
    if (err) g_error_free(err);
    if (!ok) { key.fill('\0'); throw std::runtime_error("Cannot save profile key in desktop keyring"); }
    return key;
}
#endif

class Worker : public QObject {
    Q_OBJECT
    std::unique_ptr<Engine> engine;
    std::optional<Network> net;
    QString root;
    QVariantMap state;
    bool authenticated = false, running = false, online = false;
    QString room;
    bool relayOnly = false;
    QVariantList history;
    QString selectedId, selectedDigest;
    QString selectedPeer;
    bool shutdownUnconfirmed = false;
    QElapsedTimer lastHistory, lastTimeline, lastRoomSnapshot;
    int listenPort = 0;

    void ensureEngine(int port) {
        require(!shutdownUnconfirmed, "Shutdown unconfirmed; restart TheMatrix before reconnecting");
        require(!engine, "Disconnect before opening another session");
        require(port > 0 && port <= 65535, "Invalid port");
        require(!root.isEmpty() && QDir::isAbsolutePath(root), "No private profile path available");
        require(!QFileInfo(root).isSymLink() && QDir().mkpath(root), "Cannot create private profile");
#ifndef _WIN32
        require(QFile::setPermissions(root, QFileDevice::ReadOwner | QFileDevice::WriteOwner | QFileDevice::ExeOwner), "Cannot secure profile");
#else
        // QStandardPaths::AppLocalDataLocation is under the current user's
        // LocalAppData. Inherit Windows ACLs rather than applying POSIX bits.
        const QString canonical=QFileInfo(root).canonicalFilePath();
        const QString local=QFileInfo(qEnvironmentVariable("LOCALAPPDATA")).canonicalFilePath();
        require(!local.isEmpty() && canonical.startsWith(local+"/",Qt::CaseInsensitive),
                "Windows profile must stay in the current user's LocalAppData");
#endif
        QByteArray key;
        try {
            engine = std::make_unique<Engine>((root + "/state").toUtf8().constData(),
                (root + "/downloads").toUtf8().constData(), uint16_t(port), Engine::Profile::Desktop);
            listenPort = port;
            key = profileKey(root);
            engine->unlock_identity(reinterpret_cast<const uint8_t *>(key.constData()), size_t(key.size()));
            engine->configure_relay_only(relayOnly);
        } catch (...) { key.fill('\0'); engine.reset(); throw; }
        key.fill('\0');
    }
    void clearSession() {
        net.reset();
        bool clean = true;
        if (engine) {
            try { engine->shutdown(); } catch (...) { clean = false; }
        }
        engine.reset();
        authenticated = running = online = false;
        shutdownUnconfirmed = shutdownUnconfirmed || !clean;
        room.clear(); selectedId.clear(); selectedDigest.clear(); selectedPeer.clear();
        history.clear(); state.clear();
        lastHistory.invalidate(); lastTimeline.invalidate(); lastRoomSnapshot.invalidate();
        if (shutdownUnconfirmed) {
            state["phase"] = "ShutdownFailed";
            throw std::runtime_error("Shutdown unconfirmed; restart TheMatrix before reconnecting");
        }
    }
    void begin() {
        auto before = record(engine->status()).value("revision").toULongLong();
        engine->resume();
        if (record(engine->status()).value("revision").toULongLong() != before)
            engine->wait_for_change(before);
        net.emplace(engine->network());
        running = true;
        online = authenticated;
    }
    void matrix(tm_matrix_action &a, bool timelineOnly = false) {
        auto v = record(engine->matrix_command(&a));
        // Failed reads must not replace visible history with an empty page.
        const bool available = v.value("snapshot_available").toBool();
        const auto newRoom = v.value("room_id").toString();
        const bool sameRoom = newRoom == room && !room.isEmpty();
        if (!timelineOnly) {
            for (auto k : {"user_id","room_id","rooms","rooms_total","auto_download","notice","roster"})
                state[k] = v.value(k);
        }
        state["snapshot_available"] = available;
        if (available || !sameRoom) {
            state["timeline"] = v.value("timeline");
            if (!timelineOnly) {
                state["members"] = v.value("members");
                state["members_total"] = v.value("members_total");
            }
        }
        room = newRoom;
    }
    template<class Read> QVariantList pages(Read read, bool &limited) {
        QVariantList out;
        for (uint32_t offset = 0; offset < 256; offset += 64) {
            auto page = list(read(offset)); out.append(page);
            if (page.size() < 64) { limited = false; return out; }
        }
        limited = true; return out;
    }
    void poll(bool background, int tab, bool diagnostics = false) {
        if (!engine) return;
        state["phase"] = record(engine->status()).value("phase");
        if ((state["phase"].toString() != "Running" && running) || state["phase"].toString() == "Failed") {
            const auto phase = state.value("phase");
            clearSession();
            state["phase"] = phase;
            state["notice"] = "Worker stopped. Restore the saved session to reconnect.";
        }
        if (!running || !net) return;
        auto snap = record(net->snapshot());
        for (auto k : {"peer_id","connections","inventory_entries","relay_server"}) state[k] = snap.value(k);
        state["routes"] = parse(net->last_discovery_route_count()).toVariant();
        state["network_profile"] = "desktop";
        state["listen_port"] = listenPort;
        if (!lastHistory.isValid() || lastHistory.elapsed() >= 2500) {
            history.append(snap.value("connections"));
            while (history.size() > 60) history.removeFirst();
            state["history"] = history;
            lastHistory.start();
        }
        if (!background || tab == 1 || tab == 2) {
            bool catLimited = false;
            state["catalogue"] = pages([&](uint32_t offset){return net->catalogue(offset);}, catLimited);
            state["catalogue_limited"] = catLimited;
        }
        if (!background || tab == 2) {
        state["inventory_ids"] = list(net->transfer_ids(0));
        QVariantList local; QString cursor; bool localLimited = true;
        for (int i = 0; i < 4; ++i) {
            auto page = list(net->local_transfers(cursor.toUtf8().constData()));
            local.append(page);
            if (page.size() < 64) {localLimited = false; break;}
            auto next = page.last().toMap().value("transfer_id").toString();
            if (next.isEmpty() || next <= cursor) break;
            cursor = next;
        }
        state["local"] = local;
        bool remoteLimited = false;
        state["recipients"] = pages([&](uint32_t offset){return net->remote_recipients(offset);}, remoteLimited);
        if (!selectedId.isEmpty()) {
            auto id = selectedId.toUtf8();
            auto discovered = list(net->providers(id.constData()));
            auto offered = state.value("seed").toMap().value("providers").toList();
            for (const auto &peer : offered) if (!discovered.contains(peer)) discovered.append(peer);
            state["providers"] = discovered;
            state["progress"] = parse(net->progress(id.constData())).toVariant();
            state["localSelected"] = parse(net->local_transfer(id.constData())).toVariant();
            state["seeding"] = parse(net->seeding(id.constData())).toBool();
        }
        state["transfer_limited"] = localLimited || remoteLimited;
        }
        if (!background || tab == 1 || diagnostics) {
        bool blockLimited = false;
        auto blocked = pages([&](uint32_t offset){return net->blocked_peers(offset);}, blockLimited);
        state["blocked"] = blocked;
        state["peer_limited"] = blockLimited;
        bool connectedLimited = false;
        auto connected = pages([&](uint32_t offset){return net->connected_peers(offset);}, connectedLimited);
        state["peer_limited"] = blockLimited || connectedLimited || connected.size() > 32;
        QSet<QString> ids;
        for (auto p : connected) if (ids.size() < 32) ids.insert(p.toString());
        for (auto p : blocked) if (ids.size() < 32) ids.insert(p.toString());
        for (auto p : state.value("providers").toList()) if (ids.size() < 32) ids.insert(p.toString());
        if (!selectedPeer.isEmpty()) ids.insert(selectedPeer);
        QVariantList peers;
        auto sorted = ids.values(); sorted.sort();
        for (auto &id : sorted) {
            auto row = record(net->peer_state(id.toUtf8().constData()));
            row["id"] = id; peers.append(row);
        }
        state["peers"] = peers;
        int direct = 0, relayed = 0;
        for (const auto &item : peers) {
            auto row = item.toMap();
            if (row.value("connected").toBool()) {
                if (row.value("relayed").toBool()) ++relayed; else ++direct;
            }
        }
        state["observed_direct"] = direct;
        state["observed_relayed"] = relayed;
        }
        state["limited"] = state.value("catalogue_limited").toBool() || state.value("peer_limited").toBool() || state.value("transfer_limited").toBool();
        if (background && online && tab == 0) {
            if (!lastRoomSnapshot.isValid() || lastRoomSnapshot.elapsed() >= 30000) {
                tm_matrix_action a{}; a.kind = TM_MATRIX_SNAPSHOT;
                auto notice = state.value("notice");
                matrix(a); state["notice"] = notice;
                lastRoomSnapshot.start(); lastTimeline.start();
            } else if (!lastTimeline.isValid() || lastTimeline.elapsed() >= 8000) {
                tm_matrix_action a{}; a.kind = TM_MATRIX_REFRESH_TIMELINE;
                matrix(a, true); lastTimeline.start();
            }
        }
    }
public:
    explicit Worker(QString path) : root(std::move(path)) {}
    void close() { try { clearSession(); } catch (...) { net.reset(); engine.reset(); } }
    void run(QString op, QVariantMap args) {
        QString error;
        try {
            auto str = [&](const char *key){return args.value(key).toString().toUtf8();};
            auto id = str("id"), text = str("text"), provider = str("provider");
            tm_matrix_action a{};
            if (op == "offline" || op == "login" || op == "restore") {
                relayOnly = args.value("relay").toBool();
                ensureEngine(args.value("port",4001).toInt());
                try {
                    if (op == "offline") begin();
                    else {
                        auto server = str("server"), user = str("user"), pass = str("password");
                        a.kind = TM_MATRIX_CONNECT; a.homeserver = server.constData();
                        a.username = user.constData(); a.password = pass.constData(); a.flag = op == "restore";
                        try { matrix(a); } catch (...) { pass.fill('\0'); throw; }
                        pass.fill('\0'); authenticated = true;
                    }
                } catch (...) { close(); throw; }
            } else if (op == "disconnect") { clearSession(); state["notice"] = "Disconnected locally; room membership and protected session retained. Remote withdrawal and gateway cleanup are best-effort."; }
            else {
                require(bool(engine), "Open a session first");
                if (op == "suspend") {
                    require(running && !online && !authenticated, "For online sessions disconnect and restore explicitly");
                    auto before = record(engine->status()).value("revision").toULongLong();
                    try { engine->suspend(); } catch (...) { shutdownUnconfirmed = true; close(); throw; }
                    if (record(engine->status()).value("revision").toULongLong() != before) engine->wait_for_change(before);
                    running = false; net.reset();
                    state.clear(); history.clear();
                    selectedId.clear(); selectedDigest.clear(); selectedPeer.clear();
                } else if (op == "resume") {
                    require(!running && !authenticated, "Select an encrypted room first"); begin();
                } else if (op == "timeline") {
                    require(online, "Join an encrypted room first");
                    a.kind = TM_MATRIX_REFRESH_TIMELINE; matrix(a, true);
                } else if (op == "exportRoster" || op == "importRoster") {
                    require(online && room == args.value("room").toString(), "Room changed; reselect the roster");
                    auto url = args.value("url").toUrl(); require(url.isLocalFile(), "Choose a local file");
                    if (op == "exportRoster") {
                        a.kind = TM_MATRIX_EXPORT_ROSTER; matrix(a);
                        auto contents = state.take("roster").toString().toUtf8();
                        require(!contents.isEmpty(), "No roster returned");
                        QSaveFile file(url.toLocalFile());
                        require(file.open(QIODevice::WriteOnly) && file.write(contents) == contents.size() && file.commit(), "Cannot export roster");
                    } else {
                        QFile file(url.toLocalFile());
                        require(QFileInfo(file).isFile() && file.open(QIODevice::ReadOnly), "Cannot read roster");
                        auto contents = file.read(262145);
                        require(contents.size() <= 262144 && !contents.contains('\0'), "Invalid roster text");
                        a.kind = TM_MATRIX_INVITE_ROSTER; a.contents = contents.constData(); matrix(a);
                    }
                } else if (op == "diagnostics") {
                    auto url = args.value("url").toUrl(); require(url.isLocalFile(), "Choose a local file");
                    poll(true, 1, true);
                    QVariantMap safe; for (auto k : {"phase","connections","inventory_entries","relay_server","relayOnly","limited","network_profile","listen_port","routes","observed_direct","observed_relayed","authenticated","online"}) safe[k] = state.value(k);
                    safe["room_selected"] = !room.isEmpty();
                    safe["route_count_semantics"] = "Last successful Matrix publication; null means no confirmed publication. Observed links are a bounded sample.";
                    auto bytes = QJsonDocument::fromVariant(safe).toJson(); QSaveFile file(url.toLocalFile());
                    require(file.open(QIODevice::WriteOnly) && file.write(bytes) == bytes.size() && file.commit(), "Cannot export diagnostics");
                } else if (op == "join" || op == "create" || op == "restoreRoom") {
                    require(authenticated && !running, "Disconnect before changing an active room");
                    a.kind = op == "join" ? TM_MATRIX_JOIN_ROOM : op == "create" ? TM_MATRIX_CREATE_ROOM : TM_MATRIX_RESTORE_ROOM;
                    a.room_id = text.constData(); a.hint = text.constData();
                    matrix(a); require(!room.isEmpty(), "No room selected");
                    try { begin(); } catch (...) { close(); throw; }
                } else if (op == "send") {
                    require(online, "Join an encrypted room first");
                    a.kind = TM_MATRIX_SEND; a.body = text.constData(); matrix(a);
                } else if (op == "invite" || op == "authorize") {
                    require(online, "Join an encrypted room first");
                    a.kind = op == "invite" ? TM_MATRIX_INVITE : TM_MATRIX_AUTHORIZE;
                    a.user_id = text.constData(); matrix(a);
                } else if (op == "share") {
                    require(online && !room.isEmpty() && room == args.value("room").toString(), "Room changed; reselect the file");
                    auto url = args.value("url").toUrl();
                    QFileInfo src(url.toLocalFile());
                    require(url.isLocalFile() && src.isFile() && !src.isSymLink(), "Choose a regular local file");
                    auto outgoing = root + "/state/outgoing";
                    require(!QFileInfo(outgoing).isSymLink() && QDir().mkpath(outgoing), "Cannot stage file");
                    auto staged = outgoing + "/" + src.fileName();
                    require(QFile::copy(src.absoluteFilePath(), staged), "Cannot stage file (name may already exist)");
                    auto leaf = src.fileName().toUtf8(), rid = room.toUtf8();
                    a.kind = TM_MATRIX_SHARE; a.room_id = rid.constData(); a.filename = leaf.constData();
                    a.size = uint64_t(QFileInfo(staged).size());
                    try { matrix(a); } catch (...) { QFile::remove(staged); throw; }
                    require(QFile::remove(staged), "Offer submitted; remove private staged copy manually");
                } else if (op == "quitRoom") {
                    require(online && room == args.value("text").toString(), "Room changed");
                    a.kind = TM_MATRIX_QUIT_ROOM; a.room_id = text.constData();
                    try { matrix(a); } catch (...) { close(); throw; }
                    auto notice = state.value("notice"); clearSession(); state["notice"] = notice;
                } else if (op == "goOffline") {
                    require(online, "No online session");
                    a.kind = TM_MATRIX_GO_OFFLINE;
                    try { matrix(a); } catch (...) { close(); throw; }
                    online = authenticated = false;
                } else if (op == "relayOnly" || op == "relayServer" || op == "autoDownload" || op == "bootstrap") {
                    require(running, "Start engine first");
                    a.kind = op == "relayOnly" ? TM_MATRIX_RELAY_ONLY : op == "relayServer" ? TM_MATRIX_RELAY_SERVER :
                        op == "autoDownload" ? TM_MATRIX_AUTO_DOWNLOAD : TM_MATRIX_BOOTSTRAP;
                    a.flag = args.value("enabled").toBool(); a.address = text.constData(); matrix(a);
                    if (op == "relayOnly") relayOnly = a.flag;
                } else if (op != "poll") {
                    require(bool(net) && running, "Start engine first");
                    if (op == "refresh") net->refresh();
                    else if (op == "localInspect") {
                        selectedId = QString::fromUtf8(id); selectedDigest.clear(); state["selected"] = selectedId;
                        state["seed"] = QVariant(); state["providers"] = QVariantList{};
                        state["localSelected"] = parse(net->local_transfer(id.constData())).toVariant();
                    }
                    else if (op == "inspect" || op == "discover") {
                        auto seed = record(net->seed(id.constData()));
                        seed["filename"] = op == "inspect" ? args.value("filename") : state.value("seed").toMap().value("filename");
                        selectedId = QString::fromUtf8(id); selectedDigest = seed.value("sha256").toString();
                        state["seed"] = seed; state["selected"] = selectedId; state["providers"] = seed.value("providers");
                        if (op == "discover") net->discover(id.constData(), selectedDigest.toUtf8().constData());
                    } else if (op == "download") {
                        require(selectedId == QString::fromUtf8(id), "Inspect the selected offer first");
                        auto seed = record(net->seed(id.constData()));
                        require(seed.value("sha256").toString() == selectedDigest &&
                            seed.value("providers").toList().contains(QString::fromUtf8(provider)), "Offer changed; inspect it again");
                        net->download(id.constData(), selectedDigest.toUtf8().constData(), provider.constData());
                    } else if (op == "cancel") {
                        state["notice"] = parse(net->cancel(id.constData())).toBool() ? "Cancellation accepted" : "No active transfer cancelled";
                    } else if (op == "stopSeed") {
                        state["notice"] = parse(net->stop_seeding(id.constData())).toBool() ? "Seeding stopped" : "No seed removed";
                    } else if (op == "peer") {
                        selectedPeer = QString::fromUtf8(text);
                        net->peer_state(text.constData());
                    } else if (op == "block") {
                        net->set_blocked(text.constData(), args.value("enabled").toBool());
                        selectedPeer = QString::fromUtf8(text);
                    } else if (op == "export") {
                        auto leaf = parse(engine->verified_download(id.constData())).toString();
                        require(!leaf.isEmpty() && leaf == QFileInfo(leaf).fileName() && leaf != "." && leaf != "..", "No verified installed file");
                        auto dest = args.value("url").toUrl();
                        require(dest.isLocalFile() && QFile::copy(root + "/downloads/" + leaf, dest.toLocalFile()), "Cannot export (destination must not exist)");
                        state["notice"] = "Verified copy exported";
                    } else throw std::runtime_error("Unknown desktop operation");
                }
            }
            if (engine) {
                // Refresh snapshots without conflating a post-command read failure with a failed send.
                try { poll(op == "poll", args.value("tab", 0).toInt()); state.remove("poll_error"); }
                catch (const std::exception &) { state["poll_error"] = "Snapshot unavailable; refresh before retrying"; }
            }
        } catch (const Error &e) { error = QString("TheMatrix SDK error %1 — see C SDK error reference").arg(e.code); }
        catch (const std::exception &e) { error = QString::fromUtf8(e.what()); }
        state["opened"] = bool(engine); state["running"] = running; state["online"] = online;
        state["authenticated"] = authenticated; state["relayOnly"] = relayOnly;
        state["shutdown_unconfirmed"] = shutdownUnconfirmed;
        if (shutdownUnconfirmed) error = "Shutdown unconfirmed; restart TheMatrix before reconnecting";
        state["room_id"] = room; state["profile"] = root;
        emit finished(op, state, error);
    }
signals:
    void finished(QString op, QVariantMap state, QString error);
};

// Stable keyed rows: progress and presence changes update existing delegates
// rather than resetting the model and destroying selections or text edits.
class StableRows : public QAbstractListModel {
    Q_OBJECT
    QVariantList all, rows;
    QStringList keys, fields;
    QString filter;
    QString key(const QVariant &value) const {
        auto row = value.toMap(); QStringList parts;
        for (auto &field : keys) parts.append(row.value(field).toString());
        return parts.join(QChar(0x1f));
    }
    void reconcile() {
        QVariantList next;
        QSet<QString> seen;
        for (const auto &value : all) {
            auto row = value.toMap();
            bool match = filter.isEmpty();
            for (const auto &field : fields)
                match = match || row.value(field).toString().contains(filter, Qt::CaseInsensitive);
            if (match && !seen.contains(key(value))) {
                next.append(value); seen.insert(key(value));
            }
        }
        for (int i = rows.size()-1; i >= 0; --i) {
            if (!seen.contains(key(rows[i]))) {
                beginRemoveRows({}, i, i); rows.removeAt(i); endRemoveRows();
            }
        }
        for (int i = 0; i < next.size(); ++i) {
            int found = i;
            while (found < rows.size() && key(rows[found]) != key(next[i])) ++found;
            if (found == rows.size()) {
                beginInsertRows({}, i, i); rows.insert(i, next[i]); endInsertRows();
            } else {
                if (found != i) {
                    beginMoveRows({}, found, found, {}, i);
                    rows.move(found, i); endMoveRows();
                }
                if (rows[i] != next[i]) {
                    rows[i] = next[i]; emit dataChanged(index(i), index(i), {Qt::UserRole+1});
                }
            }
        }
    }
public:
    StableRows(QStringList keyFields, QStringList searchFields = {}, QObject *parent = nullptr)
        : QAbstractListModel(parent), keys(std::move(keyFields)), fields(std::move(searchFields)) {}
    int rowCount(const QModelIndex &parent = {}) const override { return parent.isValid() ? 0 : int(rows.size()); }
    QVariant data(const QModelIndex &i, int role) const override {
        if (!i.isValid() || i.row()<0 || i.row()>=rows.size() || role!=Qt::UserRole+1) return {};
        return rows[i.row()];
    }
    QHash<int,QByteArray> roleNames() const override { return {{Qt::UserRole+1,"rowData"}}; }
    void setRows(const QVariantList &next) { if (all != next) { all = next; reconcile(); } }
    void setFilter(QString next) { if (next != filter) { filter = std::move(next); reconcile(); } }
};

class Controller : public QObject {
    Q_OBJECT
    Q_PROPERTY(QQmlPropertyMap* state READ state CONSTANT)
    Q_PROPERTY(QAbstractItemModel* roomsModel READ roomsModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* timelineModel READ timelineModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* membersModel READ membersModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* peersModel READ peersModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* swarmModel READ swarmModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* catalogueModel READ catalogueModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* localModel READ localModel CONSTANT)
    Q_PROPERTY(QAbstractItemModel* recipientsModel READ recipientsModel CONSTANT)
    Q_PROPERTY(bool busy READ busy NOTIFY busyChanged)
    Q_PROPERTY(QString error READ error NOTIFY errorChanged)
    QThread thread;
    Worker *worker;
    QVariantMap data;
    QQmlPropertyMap properties;
    StableRows rooms{{"room_id"},{"room_id"}}, timeline{{"event_id"},{"sender","body"}}, members{{"user_id"},{"user_id","display_name","presence"}},
        peers{{"id"},{"id"}}, swarm{{"transfer_id"}}, catalogue{{"transfer_id"},{"filename","transfer_id"}}, local{{"transfer_id"}},
        recipients{{"transfer_id","recipient_peer_id"}};
    QString lastError;
    bool pending = false, pollPending = false;
    void apply(const QVariantMap &next) {
        const QVariantMap previous = data;
        data = next;
        // QQmlPropertyMap keeps object identity and notifies each changed
        // property independently. Unrelated telemetry doesn't reset controls.
        QSet<QString> changed;
        for (auto it=previous.cbegin(); it!=previous.cend(); ++it)
            if (!next.contains(it.key()) || next.value(it.key())!=it.value()) changed.insert(it.key());
        for (auto it=next.cbegin(); it!=next.cend(); ++it)
            if (!previous.contains(it.key()) || previous.value(it.key())!=it.value()) changed.insert(it.key());
        for (const auto &k : changed) properties.insert(k, next.value(k));
        rooms.setRows(next.value("rooms").toList()); timeline.setRows(next.value("timeline").toList());
        members.setRows(next.value("members").toList()); peers.setRows(next.value("peers").toList());
        swarm.setRows(next.value("catalogue").toList());
        catalogue.setRows(next.value("catalogue").toList()); local.setRows(next.value("local").toList());
        recipients.setRows(next.value("recipients").toList());
    }
public:
    explicit Controller(QString path) : worker(new Worker(std::move(path))) {
        // Predeclare properties so QML bindings subscribe before first login.
        for (auto k : {"opened","running","online","authenticated","shutdown_unconfirmed","phase","connections","inventory_entries",
                       "relay_server","relayOnly","limited","routes","peer_id","rooms","timeline","members","peers","catalogue",
                       "local","recipients","history","providers","selected","seed","room_id","user_id","notice","poll_error",
                       "snapshot_available","auto_download","profile","network_profile","listen_port","observed_direct","observed_relayed",
                       "catalogue_limited","rooms_total","members_total","localSelected","progress","seeding"})
            properties.insert(QString::fromLatin1(k), QVariant());
        worker->moveToThread(&thread);
        connect(&thread, &QThread::finished, worker, &QObject::deleteLater);
        connect(worker, &Worker::finished, this, [this](QString op,QVariantMap next,QString err){
            if (op == "poll") {
                pollPending = false;
                // A queued foreground command will publish the current state.
                // Don't expose an older poll after disconnect has been requested.
                if (!err.isEmpty()) next["poll_error"] = err;
                if (!pending) apply(next);
                return;
            }
            apply(next);
            if (lastError != err) { lastError = err; emit errorChanged(); }
            pending = false; emit busyChanged(); emit completed(op, err.isEmpty());
        });
        thread.start();
    }
    ~Controller() override {
        QMetaObject::invokeMethod(worker, [this]{worker->close();}, Qt::BlockingQueuedConnection);
        thread.quit(); thread.wait();
    }
    QQmlPropertyMap *state() {return &properties;}
    QAbstractItemModel *roomsModel() {return &rooms;}
    QAbstractItemModel *timelineModel() {return &timeline;}
    QAbstractItemModel *membersModel() {return &members;}
    QAbstractItemModel *peersModel() {return &peers;}
    QAbstractItemModel *swarmModel() {return &swarm;}
    QAbstractItemModel *catalogueModel() {return &catalogue;}
    QAbstractItemModel *localModel() {return &local;}
    QAbstractItemModel *recipientsModel() {return &recipients;}
    // Used only by the offscreen test; never submitted to the engine.
    void smokeSnapshot(const QVariantMap &next) { apply(next); }
    Q_INVOKABLE void setFilter(const QString &name, const QString &query) {
        if (name=="rooms") rooms.setFilter(query);
        else if (name=="timeline") timeline.setFilter(query);
        else if (name=="members") members.setFilter(query);
        else if (name=="peers") peers.setFilter(query);
        else if (name=="catalogue") catalogue.setFilter(query);
    }
    bool busy() const {return pending;}
    QString error() const {return lastError;}
    Q_INVOKABLE bool command(QString op, QVariantMap args) {
        if (pending) return false;
        if (op == "poll") {
            if (pollPending) return false;
            pollPending = true;
        } else {
            // One foreground request may queue behind one bounded poll.
            // Polling itself never toggles the UI busy flag.
            pending = true; emit busyChanged();
        }
        QMetaObject::invokeMethod(worker, [w=worker,op=std::move(op),args=std::move(args)]() mutable {w->run(std::move(op),std::move(args));}, Qt::QueuedConnection);
        return true;
    }
signals:
    void busyChanged();
    void errorChanged();
    void completed(QString op, bool ok);
};

static bool stableRowsSmoke() {
    StableRows model({"event_id"}, {"sender", "body"});
    int resets = 0, changes = 0;
    QObject::connect(&model, &QAbstractItemModel::modelReset, [&]{++resets;});
    QObject::connect(&model, &QAbstractItemModel::dataChanged, [&]{++changes;});
    QVariantMap a{{"event_id","one"},{"body","first"},{"sender","@maya:example.org"}};
    QVariantMap b{{"event_id","two"},{"body","second"}};
    model.setRows({a,b});
    QPersistentModelIndex keep(model.index(0));
    model.setRows({a,b});
    if (resets || changes || !keep.isValid()) return false;
    b["body"]="updated";
    model.setRows({a,b});
    if (resets || changes!=1 || !keep.isValid()) return false;
    model.setRows({b,a});
    if (resets || changes!=1 || keep.row()!=1) return false;
    model.setRows({a});
    if (resets || keep.row()!=0 || model.rowCount()!=1) return false;
    model.setFilter("MAYA");
    if (!keep.isValid() || model.rowCount()!=1) return false;
    model.setFilter("UPDATED");
    if (model.rowCount()!=0) return false;
    model.setRows({a,b});
    if (model.rowCount()!=1 || model.data(model.index(0),Qt::UserRole+1).toMap()!=b) return false;
    model.setFilter({});
    return !resets && model.rowCount()==2;
}

// All named workspace controls are actual QQuickItems. Check the layout at the
// supported minimum and at a wide desktop size, excluding intentional scroll
// contents and popups. Never start a network worker with fixture data.
// Repeater delegates are visual siblings of the Repeater; QObject ownership
// does not necessarily follow the visual tree. Inspect the actual scene.
static QQuickItem *findVisualItem(QQuickItem *root, const QString &name) {
    if (!root) return nullptr;
    if (root->objectName()==name) return root;
    for (auto *child : root->childItems())
        if (auto *match=findVisualItem(child,name)) return match;
    return nullptr;
}

static QQuickItem *workspaceItem(QObject *window, const char *name) {
    auto *quick=qobject_cast<QQuickWindow*>(window);
    return quick ? findVisualItem(quick->contentItem(),QString::fromLatin1(name)) : nullptr;
}

static QString workspaceProblem(QObject *window, const char *name) {
    auto *quick=qobject_cast<QQuickWindow*>(window);
    auto *item=workspaceItem(window,name);
    if (!quick || !item) return QStringLiteral("Missing visual item: %1").arg(QString::fromLatin1(name));
    const QRectF bounds=item->mapRectToItem(quick->contentItem(),QRectF(0,0,item->width(),item->height()));
    const QRectF viewport(-1,-1,quick->width()+2,quick->height()+2);
    if (!item->isVisible() || item->width()<24 || item->height()<20 || !viewport.contains(bounds))
        return QStringLiteral("%1: visible=%2 rect=(%3,%4 %5x%6), viewport=%7x%8")
            .arg(QString::fromLatin1(name)).arg(item->isVisible()).arg(bounds.x()).arg(bounds.y())
            .arg(bounds.width()).arg(bounds.height()).arg(quick->width()).arg(quick->height());
    return {};
}

static void settleWorkspace(int ms=120) {
    QEventLoop events;
    QTimer::singleShot(ms,&events,&QEventLoop::quit);
    events.exec();
}

// Do not schedule every page transition against one wall-clock deadline:
// Qt may coalesce overdue timers on loaded CI runners. Wait for one page,
// check its actual geometry, then move to the next page. Persistent errors
// still fail, and a page never passes based on the state of a later page.
static bool checkWorkspace(QObject *window, int page, int sub, const QSize &size,
                           const QStringList &names) {
    window->setProperty("width",size.width());
    window->setProperty("height",size.height());
    window->setProperty("tab",page);
    window->setProperty("showMembers",page==0);
    window->setProperty("transferTab",sub);
    QStringList problems;
    QElapsedTimer deadline; deadline.start();
    do {
        settleWorkspace();
        problems.clear();
        if (window->property("width").toInt()!=size.width() || window->property("height").toInt()!=size.height()
            || window->property("tab").toInt()!=page || window->property("transferTab").toInt()!=sub)
            problems.append(QStringLiteral("Requested viewport or selected page was not applied"));
        for (const auto &name : names) {
            const auto problem=workspaceProblem(window,name.toUtf8().constData());
            if (!problem.isEmpty()) problems.append(problem);
        }
        if (problems.isEmpty()) {
            qInfo("PASS workspace %dx%d page=%d sub=%d",size.width(),size.height(),page,sub);
            return true;
        }
    } while (deadline.elapsed()<900);
    qWarning("FAIL workspace %dx%d page=%d sub=%d",size.width(),size.height(),page,sub);
    for (const auto &problem : problems) qWarning().noquote()<<problem;
    return false;
}

int main(int argc, char **argv) {
#ifndef _WIN32
    umask(0077);
#endif
    QGuiApplication app(argc, argv);
    QCoreApplication::setOrganizationName("TheMatrix");
    QCoreApplication::setApplicationName("TheMatrixQt");
    QQuickStyle::setStyle("Fusion");
#ifdef _WIN32
    const QIcon desktopIcon(QStringLiteral(":/branding/thematrix-qt-panda.png"));
    if (desktopIcon.isNull()) {
        qCritical("Windows panda icon resource missing"); return 1;
    }
    app.setWindowIcon(desktopIcon);
#endif
    if (tm_c_sdk_version()!=1 || tm_engine_api_version()!=2 || tm_network_api_version()!=1) {
        qCritical("Incompatible TheMatrix SDK"); return 1;
    }
    Controller controller(QStandardPaths::writableLocation(QStandardPaths::AppLocalDataLocation));
    bool smoke = app.arguments().contains("--smoke-ui");
    bool qmlWarnings = false;
    bool smokeFailure = smoke && !stableRowsSmoke();
#ifdef _WIN32
    if (smoke) {
        const auto families = QFontDatabase::families();
        const auto *screen = app.primaryScreen();
        qInfo().noquote() << "Windows smoke platform:" << app.platformName()
                          << "font families:" << families.size()
                          << "screen:" << (screen ? screen->geometry() : QRect());
        if (families.isEmpty()) {
            qCritical("Windows GUI smoke has no usable font families");
            smokeFailure = true;
        }
    }
#endif
#ifdef _WIN32
    if (smoke) {
        // Verify the real executable resource, not just the Qt PNG.
        for (int pixels : {16, 32, 48, 256}) {
            auto icon = static_cast<HICON>(LoadImageW(GetModuleHandleW(nullptr),
                MAKEINTRESOURCEW(101), IMAGE_ICON, pixels, pixels, LR_DEFAULTCOLOR));
            if (!icon) {
                qCritical("Windows executable icon resource missing at %d px", pixels);
                smokeFailure = true;
            } else {
                DestroyIcon(icon);
            }
        }
        if (!smokeFailure) qInfo("PASS Windows executable and Qt panda icons");
    }
#endif
    QQmlApplicationEngine qml;
    if (smoke) QObject::connect(&qml, &QQmlApplicationEngine::warnings, &app,
        [&qmlWarnings](const QList<QQmlError> &warnings){
            if (!warnings.isEmpty()) qmlWarnings = true;
            for (const auto &warning : warnings) qWarning().noquote() << warning.toString();
        });
    qml.rootContext()->setContextProperty("backend", &controller);
#ifdef _WIN32
    qml.rootContext()->setContextProperty("profileProtection", QStringLiteral("Windows Credential Manager"));
#else
    qml.rootContext()->setContextProperty("profileProtection", QStringLiteral("Linux Secret Service"));
#endif
    qml.load(QUrl("qrc:/ui/Main.qml"));
    if (qml.rootObjects().isEmpty()) { qCritical("QML root window failed to load"); return 1; }
#ifdef _WIN32
    if (auto *window = qobject_cast<QQuickWindow *>(qml.rootObjects().first()))
        window->setIcon(desktopIcon);
    else {
        qCritical("Cannot assign the Windows application icon"); return 1;
    }
#endif
    if (smoke) {
        auto *window = qml.rootObjects().first();
        // Exercise populated and empty states, not just an empty landing page.
        QVariantMap event{{"event_id","test-event"},{"sender","@friend:example.org"},{"body","test body"},{"file",false}};
        QVariantMap room{{"room_id","!test:example.org"},{"invited",false}};
        QVariantMap member{{"user_id","@friend:example.org"},{"display_name","A participant with a long display name"},{"membership","Join"},{"presence","Online"},{"trusted",true}};
        QVariantMap peer{{"id","test-peer-with-a-long-identifier"},{"connected",true},{"relayed",false},{"blocked",false}};
        QVariantMap offer{{"transfer_id","test-offer"},{"filename","A long filename for the layout regression.txt"},{"size",4096}};
        QVariantMap local{{"transfer_id","local-only"},{"filename","Local download.pdf"},{"phase","Transferring"},{"completed",1024},{"total",4096},{"seeding",false}};
        QVariantMap shared{{"transfer_id","seed-only"},{"filename","Shared notes.txt"},{"completed",0},{"total",0},{"seeding",true}};
        QVariantMap recipient{{"transfer_id","test-offer"},{"filename","example.txt"},{"recipient_peer_id","test-peer"},{"completed_bytes",1024},{"total_bytes",4096},{"complete",false}};
        QVariantMap seed{{"sha256",QString(64,'a')},{"size",4096},{"providers",QVariantList{"peer-a","peer-b"}}};
        QVariantMap fixture{{"timeline",QVariantList{event}},{"rooms",QVariantList{room}},{"rooms_total",1},
            {"members",QVariantList{member}},{"members_total",1},{"peers",QVariantList{peer}},
            {"catalogue",QVariantList{offer}},{"local",QVariantList{shared,local}},{"recipients",QVariantList{recipient}},
            {"localSelected",local},{"seed",seed},{"selected","test-offer"},{"providers",QVariantList{"peer-a","peer-b"}},
            {"connections",1},{"phase","Running"},{"running",true},{"online",true},{"authenticated",true},
            {"room_id","!test:example.org"},{"user_id","@local:example.org"},{"opened",false}};
        controller.smokeSnapshot(fixture);
        // Run the entire smoke scenario in a single event-loop task. Each
        // transition is followed by its own event-loop settle and assertions.
        QTimer::singleShot(0,&app,[window,fixture,&controller,&app,&qmlWarnings,&smokeFailure]() mutable {
            settleWorkspace(180);
            auto *draft=workspaceItem(window,"messageComposer");
            auto *provider=workspaceItem(window,"providerSelector");
            if (!draft || !provider) {
                qWarning("Missing composer or provider selector");
                smokeFailure=true;
            } else {
                draft->setProperty("text","draft must survive");
                provider->setProperty("chosenProvider","peer-b");
                provider->setProperty("currentIndex",1);
                fixture["connections"]=3;
                fixture["history"]=QVariantList{0,3};
                fixture["providers"]=QVariantList{"peer-b","peer-a"};
                controller.smokeSnapshot(fixture);
                settleWorkspace(180);
                if (draft->property("text").toString()!="draft must survive"
                    || provider->property("chosenProvider").toString()!="peer-b"
                    || provider->property("currentText").toString()!="peer-b") {
                    qWarning("Draft or provider identity changed during telemetry refresh");
                    smokeFailure=true;
                }
            }
            auto checkTitle = [&](const char *name, const QString &expected) {
                auto *item = workspaceItem(window, name);
                if (!item || item->property("text").toString() != expected) {
                    qWarning("Unexpected filename in %s", name);
                    smokeFailure = true;
                }
            };
            const QStringList navigation{"nav0","nav1","nav2","nav3","sessionAction"};
            const char *pages[]={"conversationPage","swarmPage","transfersPage","settingsPage"};
            const char *controls[]={"messageComposer","peerInspector","providerSelector","accountSettings"};
            for (const auto &size : {QSize(960,660),QSize(1440,900),QSize(1920,1080)}) {
                for (int page=0;page<4;++page) {
                    QStringList names=navigation;
                    names.append(QString::fromLatin1(pages[page]));
                    names.append(QString::fromLatin1(controls[page]));
                    if (page==0) names << "roomFilter" << "findMessages";
                    if (page==2) names << "fileFilter";
                    if (!checkWorkspace(window,page,0,size,names)) smokeFailure=true;
                    if (page==0) {
                        window->setProperty("finding",true);
                        names.append(QStringLiteral("messageFilter"));
                        if (!checkWorkspace(window,page,0,size,names)) smokeFailure=true;
                        window->setProperty("finding",false);
                    }
                    if (page==1) {
                        window->setProperty("showSeeds",true);
                        names.append("swarmSeeds");
                        if (!checkWorkspace(window,page,0,size,names)) smokeFailure=true;
                        checkTitle("swarmFilename", "A long filename for the layout regression.txt");
                        window->setProperty("showSeeds",false);
                    }
                    if (page==2) {
                        checkTitle("offerFilename", "A long filename for the layout regression.txt");
                        for (int sub=1;sub<=2;++sub) {
                            names=navigation;
                            names.append("transfersPage");
                            names.append(sub==1?"localTransferActions":"recipientReports");
                            if (!checkWorkspace(window,page,sub,size,names)) smokeFailure=true;
                            if (sub==1) {
                                checkTitle("seedFilename", "Shared notes.txt");
                                checkTitle("managedFilename", "Local download.pdf");
                            } else checkTitle("recipientFilename", "example.txt");
                        }
                    }
                }
            }
            controller.smokeSnapshot({});
            window->setProperty("tab",0);
            window->setProperty("showMembers",false);
            settleWorkspace(180);
            if (smokeFailure) qCritical("Workspace layout or control-state regression");
            if (qmlWarnings) qCritical("QML warnings during GUI smoke");
            if (!qmlWarnings && !smokeFailure) qInfo("PASS Qt desktop GUI smoke");
            app.exit(qmlWarnings || smokeFailure ? 1 : 0);
        });
    }
    return app.exec();
}
#include "main.moc"
