import Foundation

/// The SD card of a homebrew port: a small NSP plus a `switch/` folder for the SD root
/// (Spider-Man: Edge of Time NX, Mario Kart World [port] and their kin), read by the game as
/// `sdmc:/switch/...`.
///
/// The engine already mounts it (`nn::fs::MountSdCard` in the host points at `$DM_SDCARD`), and
/// the chain sets `DM_SDCARD` to `Documents/games/<title id>/sdmc`, so the store is
/// `games/<title id>/sdmc/switch/...`: isolated per game, carried by an IPA export with the
/// game's other files, and seeded on the player only where a file is absent (an overwrite
/// install never replaces what the game or the player changed).
///
/// The user imports the zip as it is — no unpacking by hand. Inside a zip (or folder), every
/// game container pairs with the `switch/` folder in the same directory, at any depth; a game
/// with no `switch/` beside it imports as an ordinary NSP and says so. The copying is the Rust
/// core's (`ibuilder_sdmc_*`, crates/ibuilder-mods `sdmc`): streamed, ZIP64 read, the space
/// checked before the first byte, progress in bytes. This file classifies what the picker
/// handed over, pairs each `switch/` tree with its game, and keeps a tree in
/// `Documents/pending-switch/<game name>/` when the title id cannot be read yet, attaching it
/// as soon as the library knows the game.
enum SwitchImport {
    struct Report {
        let files: Int
        let bytes: Int64
        let games: [String]
        let notes: [String]
    }

    struct Pair {
        let index: Int
        let dir: String
        let game: String?
        let switchFiles: Int
        let switchBytes: Int64
        let gameBytes: Int64
    }

    struct ImportError: Error { let message: String }

    static let gameKinds: Set<String> = ["nsp", "xci", "nsz", "xcz", "ibz", "nup"]

    /// Progress in words, throttled to whole percents: « 正在导入 switch… 45%（3.6 GB / 8.1 GB） »
    /// in the player's language.
    final class ProgressBox {
        private let label: String
        private let show: @MainActor (String) -> Void
        private var lastPercent = -1

        init(label: String, show: @escaping @MainActor (String) -> Void) {
            self.label = label
            self.show = show
        }

        func report(done: UInt64, total: UInt64) {
            guard total > 0 else { return }
            let percent = Int(done * 100 / total)
            guard percent != lastPercent else { return }
            lastPercent = percent
            let doneText = ByteCountFormatter.string(fromByteCount: Int64(done), countStyle: .file)
            let totalText = ByteCountFormatter.string(fromByteCount: Int64(total), countStyle: .file)
            let line = String(localized: "\(label) \(percent)% (\(doneText) / \(totalText))")
            let show = self.show
            Task { @MainActor in show(line) }
        }
    }

    private static let progressCallback: @convention(c) (UInt64, UInt64, UnsafeMutableRawPointer?) -> Void = {
        done, total, ctx in
        guard let ctx else { return }
        Unmanaged<ProgressBox>.fromOpaque(ctx).takeUnretainedValue().report(done: done, total: total)
    }

    // MARK: - The Rust core

    /// Files and bytes of `games/<title id>/sdmc/switch/` (0, 0 when the game has none).
    static func summary(titleId: String) -> (files: Int, bytes: Int64) {
        guard Mods.valid(titleId) else { return (0, 0) }
        let text = Engine.text { buf, cap in
            Engine.documents.path.withCString { d in
                titleId.withCString { ibuilder_sdmc_summary(d, $0, buf, cap) }
            }
        }
        let f = text.split(separator: "\t").map(String.init)
        guard f.count == 2 else { return (0, 0) }
        return (Int(f[0]) ?? 0, Int64(f[1]) ?? 0)
    }

    /// One line for the game page: « aucun », or the file count and size.
    static func summaryLine(titleId: String) -> String {
        let s = summary(titleId: titleId)
        if s.files == 0 { return String(localized: "aucun") }
        let size = ByteCountFormatter.string(fromByteCount: s.bytes, countStyle: .file)
        return String(localized: "\(s.files) fichiers · \(size)")
    }

    /// The pairs of a package (zip or folder): each game with the `switch/` beside it.
    /// Blocking: off the main thread, the caller holds any security scope.
    static func pairs(path: String) -> Result<[Pair], ImportError> {
        var buf = [CChar](repeating: 0, count: 64 * 1024)
        let rc = path.withCString { ibuilder_sdmc_pairs($0, &buf, Int32(buf.count)) }
        let text = String(cString: buf)
        guard rc == 0 else {
            return .failure(ImportError(message: text.isEmpty ? Engine.lastError() : text))
        }
        var out: [Pair] = []
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard f.count == 7, f[0] == "pair", let index = Int(f[1]) else { continue }
            out.append(Pair(
                index: index, dir: f[2], game: f[3].isEmpty ? nil : f[3],
                switchFiles: Int(f[4]) ?? 0, switchBytes: Int64(f[5]) ?? 0,
                gameBytes: Int64(f[6]) ?? 0))
        }
        return .success(out)
    }

    /// The free space importing pair `index` needs at its peak (title id empty: gross).
    static func needed(titleId: String, path: String, index: Int) -> Int64? {
        var buf = [CChar](repeating: 0, count: 512)
        let rc = Engine.documents.path.withCString { d in
            titleId.withCString { t in
                path.withCString { ibuilder_sdmc_needed(d, t, $0, Int32(index), &buf, Int32(buf.count)) }
            }
        }
        guard rc >= 0 else { return nil }
        return Int64(String(cString: buf))
    }

    /// Imports pair `index`'s `switch/` tree for this game (-1: every pair's). Blocking.
    static func importFrom(
        path: String, titleId: String, index: Int, progress: ProgressBox?
    ) -> Result<Report, ImportError> {
        var buf = [CChar](repeating: 0, count: 16 * 1024)
        let ctx = progress.map { Unmanaged.passUnretained($0).toOpaque() }
        let rc = Engine.documents.path.withCString { d in
            titleId.withCString { t in
                path.withCString {
                    ibuilder_sdmc_import(
                        d, t, $0, Int32(index), Engine.freeBytes,
                        progress == nil ? nil : progressCallback, ctx, &buf, Int32(buf.count))
                }
            }
        }
        let text = String(cString: buf)
        guard rc == 0 else {
            return .failure(ImportError(message: text.isEmpty ? Engine.lastError() : text))
        }
        var files = 0, bytes: Int64 = 0, games: [String] = [], notes: [String] = []
        for line in text.split(separator: "\n") {
            let f = line.split(separator: "\t", maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
            guard f.count == 2 else { continue }
            switch f[0] {
            case "files": files = Int(f[1]) ?? 0
            case "bytes": bytes = Int64(f[1]) ?? 0
            case "game": games.append(f[1])
            case "note": notes.append(f[1])
            default: break
            }
        }
        return .success(Report(files: files, bytes: bytes, games: games, notes: notes))
    }

    /// Pair `index`'s game container(s) into `Documents/games/`, by file name. Blocking.
    static func extractGame(
        path: String, index: Int, progress: ProgressBox?
    ) -> Result<[String], ImportError> {
        var buf = [CChar](repeating: 0, count: 16 * 1024)
        let ctx = progress.map { Unmanaged.passUnretained($0).toOpaque() }
        let rc = Engine.documents.path.withCString { d in
            path.withCString {
                ibuilder_sdmc_extract_game(
                    d, $0, Int32(index), Engine.freeBytes,
                    progress == nil ? nil : progressCallback, ctx, &buf, Int32(buf.count))
            }
        }
        let text = String(cString: buf)
        guard rc == 0 else {
            return .failure(ImportError(message: text.isEmpty ? Engine.lastError() : text))
        }
        let games = text.split(separator: "\n").compactMap { line -> String? in
            let f = line.split(separator: "\t", maxSplits: 1).map(String.init)
            return f.count == 2 && f[0] == "game" ? f[1] : nil
        }
        return .success(games)
    }

    /// The space verdict before anything is written, in the player's words, or nil when it
    /// fits. `needed` is the peak the Rust core computed for every pair being imported.
    static func spaceRefusal(needed: Int64) -> String? {
        let free = Engine.freeBytes
        guard free >= 0, needed > free else { return nil }
        let need = ByteCountFormatter.string(fromByteCount: needed, countStyle: .file)
        let short = ByteCountFormatter.string(fromByteCount: needed - free, countStyle: .file)
        let have = ByteCountFormatter.string(fromByteCount: free, countStyle: .file)
        return String(localized: "Espace insuffisant : il faut environ \(need) de libre, il manque \(short) (libre : \(have)). Libère de l'espace puis réimporte ; rien n'a été écrit.")
    }

    /// An error line for the player: the Rust core's space verdict is already in Chinese with
    /// its numbers, shown as it is; anything else gets the localized frame.
    static func failureLine(_ message: String) -> String {
        if message.hasPrefix("空间不足") { return message }
        return String(localized: "Import du dossier switch impossible : \(message)")
    }

    // MARK: - Pairing a switch/ tree with its game

    /// The base title id of a game file: the `[ID]` of its name first, else its content metas
    /// (an update or DLC names its base game). Blocking: off the main thread.
    nonisolated static func titleId(ofGameFile url: URL) -> String? {
        if let id = FolderScan.titleId(in: url.lastPathComponent) {
            return baseId(id)
        }
        _ = Engine.loadDirectKeys(reason: "portage switch")
        guard let meta = Engine.readContentMetas(path: url.path).flatMap(PackageMetaLogic.primary)
        else { return nil }
        switch ContentKind.of(meta: meta, titleId: meta.titleIdHex) {
        case .base: return meta.titleIdHex.uppercased()
        case .update(let of), .dlc(let of): return of.uppercased()
        }
    }

    nonisolated private static func baseId(_ id: String) -> String {
        switch ContentKind.of(titleId: id) {
        case .base: return id.uppercased()
        case .update(let of), .dlc(let of): return of.uppercased()
        }
    }

    nonisolated private static func isDirectory(_ url: URL) -> Bool {
        (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false
    }

    nonisolated private static func isZip(_ url: URL) -> Bool {
        if url.pathExtension.lowercased() == "zip" { return true }
        guard let fh = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? fh.close() }
        let head = (try? fh.read(upToCount: 4)) ?? Data()
        return head == Data([0x50, 0x4B, 0x03, 0x04]) || head == Data([0x50, 0x4B, 0x05, 0x06])
    }

    /// The library's portage entry: a whole-package zip/folder (NSP + `switch/` in the same
    /// directory, at any depth), or the NSP and the `switch` folder picked together. Loose
    /// game files go through the ordinary registration (`register`, on the main actor, exactly
    /// as a single pick); each pair's game lands in `games/` and its `switch/` tree is
    /// imported for that game, or kept pending until the game is recognised. The space for the
    /// whole batch is checked before anything is written. Returns the message to show;
    /// `showProgress` receives the running percentage lines.
    @MainActor
    static func handleBatch(
        _ urls: [URL],
        register: @escaping @MainActor (URL) -> Void,
        showProgress: @escaping @MainActor (String) -> Void
    ) async -> String {
        await Task.detached(priority: .userInitiated) {
            handleBatchOffMain(urls, register: register, showProgress: showProgress)
        }.value
    }

    nonisolated private static func handleBatchOffMain(
        _ urls: [URL],
        register: @escaping @MainActor (URL) -> Void,
        showProgress: @escaping @MainActor (String) -> Void
    ) -> String {
        var scopes: [URL] = []
        for url in urls where url.startAccessingSecurityScopedResource() { scopes.append(url) }
        defer { scopes.forEach { $0.stopAccessingSecurityScopedResource() } }

        var gameFiles: [URL] = []
        var sources: [URL] = []   // zips and folders that may hold pairs
        for url in urls {
            if isDirectory(url) || isZip(url) {
                sources.append(url)
            } else if gameKinds.contains(url.pathExtension.lowercased()) {
                gameFiles.append(url)
            }
        }
        guard !gameFiles.isEmpty || !sources.isEmpty else {
            return String(localized: "Rien à importer : choisis le NSP et le dossier switch ensemble, ou le zip du portage (NSP + switch/).")
        }

        // the game picked beside a switch folder names the title id for switch-only pairs
        var batchTid: String?
        var batchKey: String?
        for url in gameFiles {
            if batchTid == nil { batchTid = titleId(ofGameFile: url) }
            if batchKey == nil { batchKey = url.deletingPathExtension().lastPathComponent }
        }

        // every pair of every source, and the space the whole batch needs, before any write
        var planned: [(src: URL, pair: Pair)] = []
        var lines: [String] = []
        for src in sources {
            switch pairs(path: src.path) {
            case .success(let found) where !found.isEmpty:
                planned.append(contentsOf: found.map { (src, $0) })
            case .success:
                lines.append(String(localized: "\(src.lastPathComponent) : ni jeu ni dossier switch dedans, rien à importer."))
            case .failure(let e):
                lines.append(failureLine(e.message))
            }
        }
        var neededTotal: Int64 = 0
        for (src, pair) in planned {
            let tid = pair.game.flatMap { FolderScan.titleId(in: $0) }.map(baseId) ?? batchTid ?? ""
            neededTotal += needed(titleId: tid, path: src.path, index: pair.index)
                ?? (pair.switchBytes + pair.gameBytes)
        }
        if let refusal = spaceRefusal(needed: neededTotal) {
            return refusal
        }

        if !gameFiles.isEmpty {
            // registered before the batch's scopes are released: the bookmark is made from
            // the picked URL, which dies with its scope
            let files = gameFiles
            let done = DispatchSemaphore(value: 0)
            Task { @MainActor in
                files.forEach(register)
                done.signal()
            }
            done.wait()
            lines.append(String(localized: "Jeu ajouté : \(gameFiles.map(\.lastPathComponent).joined(separator: ", "))."))
        }
        if sources.isEmpty {
            lines.append(String(localized: "Aucun dossier switch choisi : ajoute-le depuis la page du jeu, ou choisis le NSP et le dossier switch ensemble."))
        }
        for (src, pair) in planned {
            lines.append(importPair(
                src, pair: pair, batchTid: batchTid, batchKey: batchKey, showProgress: showProgress))
        }
        return lines.joined(separator: "\n")
    }

    /// One pair: its game lands in `games/` and names the title id; its `switch/` tree is
    /// imported for that game (or the batch's), or kept pending. A game with no `switch/`
    /// beside it is an ordinary import, and says so.
    nonisolated private static func importPair(
        _ src: URL, pair: Pair, batchTid: String?, batchKey: String?,
        showProgress: @escaping @MainActor (String) -> Void
    ) -> String {
        var tid = batchTid
        var key = batchKey
        var gameLine: String?
        if let game = pair.game {
            if key == nil { key = (game as NSString).deletingPathExtension }
            let box = ProgressBox(
                label: String(localized: "Extraction du jeu…"), show: showProgress)
            switch extractGame(path: src.path, index: pair.index, progress: box) {
            case .success(let games):
                for name in games where tid == nil {
                    tid = titleId(ofGameFile: Engine.gamesDir.appendingPathComponent(name))
                }
                gameLine = String(localized: "Jeu ajouté : \(games.joined(separator: ", ")).")
            case .failure(let e):
                return failureLine(e.message)
            }
        }
        guard pair.switchFiles > 0 else {
            // no switch/ beside this game: an ordinary NSP import, said plainly
            let name = pair.game ?? src.lastPathComponent
            return [gameLine, String(localized: "\(name) : aucun dossier switch dans le même dossier, importé comme un NSP ordinaire. Si le portage a un dossier switch, ajoute-le depuis la page du jeu.")]
                .compactMap { $0 }.joined(separator: "\n")
        }
        if tid == nil, let id = FolderScan.titleId(in: src.lastPathComponent) {
            tid = baseId(id)
        }
        if let tid {
            let box = ProgressBox(
                label: String(localized: "Import du dossier switch…"), show: showProgress)
            switch importFrom(path: src.path, titleId: tid, index: pair.index, progress: box) {
            case .success(let r):
                RunJournal.app("switch : \(r.files) fichier(s) importés pour \(tid) depuis \(src.lastPathComponent)")
                let size = ByteCountFormatter.string(fromByteCount: r.bytes, countStyle: .file)
                let line = String(localized: "switch importé : \(r.files) fichier(s) (\(size)) dans sdmc/switch. Le jeu les lit comme sdmc:/switch/… ; l'export IPA les emporte.")
                return [gameLine, line].compactMap { $0 }.joined(separator: "\n")
            case .failure(let e):
                return [gameLine, failureLine(e.message)].compactMap { $0 }.joined(separator: "\n")
            }
        }
        // the game is not recognised yet: keep the package, attach its switch tree later
        let name = key ?? src.deletingPathExtension().lastPathComponent
        if stashPending(src, key: name, pairIndex: pair.index) {
            return [gameLine, String(localized: "Le jeu est ajouté, mais son identifiant est encore inconnu : le dossier switch est gardé et sera attaché dès que le jeu sera reconnu (après l'import ou le build). Tu peux aussi l'ajouter depuis la page du jeu.")]
                .compactMap { $0 }.joined(separator: "\n")
        }
        return [gameLine, String(localized: "Import du dossier switch impossible : le jeu n'est pas encore reconnu, ajoute le dossier switch depuis la page du jeu.")]
            .compactMap { $0 }.joined(separator: "\n")
    }

    // MARK: - Pending switch/ trees (the game not recognised yet)

    static var pendingRoot: URL { Engine.documents.appendingPathComponent("pending-switch", isDirectory: true) }

    nonisolated private static func pendingKey(_ name: String) -> String {
        let cleaned = name.unicodeScalars.map { "/:\\".unicodeScalars.contains($0) ? "_" : Character($0) }
        let key = String(cleaned).trimmingCharacters(in: .whitespaces)
        return key.isEmpty ? "portage" : key
    }

    /// Copies the picked package whole into `pending-switch/<key>/` with its pair index (the
    /// picker URL dies with its scope, so nothing may point at it later).
    nonisolated private static func stashPending(_ src: URL, key: String, pairIndex: Int) -> Bool {
        let fm = FileManager.default
        let box = pendingRoot.appendingPathComponent(pendingKey(key), isDirectory: true)
        let dest = box.appendingPathComponent(src.lastPathComponent)
        do {
            try fm.createDirectory(at: box, withIntermediateDirectories: true)
            try? fm.removeItem(at: dest)
            try fm.copyItem(at: src, to: dest)
            try "\(pairIndex)\n".write(
                to: box.appendingPathComponent("pair.txt"), atomically: true, encoding: .utf8)
            RunJournal.app("switch : en attente dans pending-switch/\(box.lastPathComponent) (jeu pas encore reconnu)")
            return true
        } catch {
            RunJournal.app("switch : mise en attente impossible (\(error.localizedDescription))")
            return false
        }
    }

    private static let pendingGate = NSLock()
    nonisolated(unsafe) private static var applyingPending = false

    /// Attaches every pending `switch/` tree whose game the library now knows: an import row
    /// with a title id under the same name, or a built game's folder whose `source.txt` names
    /// it. Cheap when nothing is pending; one pass at a time. Returns the lines to show.
    @MainActor
    static func applyPending(library: LibraryStore) async -> String? {
        let fm = FileManager.default
        guard let boxes = try? fm.contentsOfDirectory(at: pendingRoot, includingPropertiesForKeys: nil),
              !boxes.isEmpty else { return nil }
        pendingGate.lock()
        if applyingPending { pendingGate.unlock(); return nil }
        applyingPending = true
        pendingGate.unlock()
        defer {
            pendingGate.lock(); applyingPending = false; pendingGate.unlock()
        }
        // name (lowercased, no extension) -> title id, from what the library already read
        var known: [String: String] = [:]
        for e in library.imports {
            if let tid = e.titleId { known[e.name.lowercased()] = baseId(tid) }
        }
        for g in library.games {
            known[g.name.lowercased()] = g.id.uppercased()
            let src = Engine.gameDir(g.id).appendingPathComponent("source.txt")
            if let text = try? String(contentsOf: src, encoding: .utf8) {
                let base = (text.trimmingCharacters(in: .whitespacesAndNewlines) as NSString)
                    .deletingPathExtension
                if !base.isEmpty { known[base.lowercased()] = g.id.uppercased() }
            }
        }
        let boxesCopy = boxes
        let knownCopy = known
        return await Task.detached(priority: .userInitiated) {
            var lines: [String] = []
            for box in boxesCopy {
                guard let tid = knownCopy[box.lastPathComponent.lowercased()],
                      let items = try? FileManager.default.contentsOfDirectory(
                          at: box, includingPropertiesForKeys: nil),
                      let src = items.first(where: {
                          !$0.lastPathComponent.hasPrefix(".") && $0.lastPathComponent != "pair.txt"
                      })
                else { continue }
                let index = (try? String(
                    contentsOf: box.appendingPathComponent("pair.txt"), encoding: .utf8))
                    .flatMap { Int($0.trimmingCharacters(in: .whitespacesAndNewlines)) } ?? -1
                if case .success(let r) = importFrom(
                    path: src.path, titleId: tid, index: index, progress: nil) {
                    try? FileManager.default.removeItem(at: box)
                    RunJournal.app("switch : \(r.files) fichier(s) attachés à \(tid) (en attente depuis \(box.lastPathComponent))")
                    lines.append(String(localized: "Dossier switch attaché à \(box.lastPathComponent) : \(r.files) fichier(s)."))
                }
            }
            return lines.isEmpty ? nil : lines.joined(separator: "\n")
        }.value
    }
}
