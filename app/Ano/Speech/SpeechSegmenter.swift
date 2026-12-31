import Foundation

/// 生成中の返答から、読み上げる文を確定した順に取り出す。
///
/// 返答の全体を渡すたびに、まだ読んでいない部分だけを返す。コードブロックは読まない。
/// 話し方のタグの途中では区切らず、続いているタグは次の文にも付ける。
struct SpeechSegmenter {
    /// これより短い文は、次の文とまとめて合成する（短すぎると抑揚が不自然になるため）。
    private static let shortest = 12
    private static let terminators: Set<Character> = ["。", "！", "？", "!", "?", "．"]
    private static let closers: Set<Character> = ["」", "』", "）", ")", "】", "\"", "”", "*"]

    /// 読み終えた文字数。
    private var consumed = 0
    private var insideCode = false
    private var tags = SpeechTagCarry()

    /// 届いたところまでで確定した文。
    mutating func update(_ text: String) -> [String] { take(text, complete: false) }

    /// 返答が終わったときの残り。次の返答に備えて最初に戻す。
    mutating func finish(_ text: String) -> [String] {
        defer { self = SpeechSegmenter() }
        return take(text, complete: true)
    }

    private mutating func take(_ text: String, complete: Bool) -> [String] {
        let rest = Array(text.dropFirst(consumed))
        var segments: [String] = []
        var pending = ""
        /// `pending` の手前まで。確定していない文は次に読み直す。
        var settled = 0
        var settledInsideCode = insideCode
        var index = 0

        func settle(force: Bool) {
            let words = SpeechTags.removed(from: pending).trimmingCharacters(in: .whitespacesAndNewlines)
            guard force || words.count >= Self.shortest else { return }
            if let spoken = tags.apply(to: pending) { segments.append(spoken) }
            pending = ""
            settled = index
            settledInsideCode = insideCode
        }

        while index < rest.count {
            let lineEnd = rest[index...].firstIndex(of: "\n")
            let line = rest[index..<(lineEnd ?? rest.count)]
            let atLineStart = consumed + index == 0 || (index > 0 ? rest[index - 1] == "\n" : previous(text) == "\n")
            if atLineStart {
                let trimmed = line.drop(while: \.isWhitespace)
                // 行が終わるまでは、コードブロックの始まりかどうか決まらない。
                if lineEnd == nil, !complete, !trimmed.isEmpty, trimmed.allSatisfy({ $0 == "`" || $0 == "~" }) { break }
                if trimmed.starts(with: "```") || trimmed.starts(with: "~~~") {
                    if lineEnd == nil, !complete { break }
                    index = lineEnd.map { $0 + 1 } ?? rest.count
                    insideCode.toggle()
                    settle(force: true)
                    continue
                }
            }
            if insideCode {
                index = lineEnd.map { $0 + 1 } ?? rest.count
                settle(force: true)
                continue
            }
            // 行の中を文に分ける。
            let end = lineEnd ?? rest.count
            while index < end {
                if case .tag(let tagEnd) = SpeechTags.match(in: rest, from: index, to: end) {
                    pending.append(contentsOf: rest[index..<tagEnd])
                    index = tagEnd
                    continue
                }
                let character = rest[index]
                pending.append(character)
                index += 1
                guard Self.terminators.contains(character) else { continue }
                // 続く記号と閉じ括弧、閉じタグまでが、この文。
                while index < end {
                    if Self.terminators.contains(rest[index]) || Self.closers.contains(rest[index]) {
                        pending.append(rest[index])
                        index += 1
                    } else if rest[index] == "<", index + 1 < end, rest[index + 1] == "/",
                              case .tag(let tagEnd) = SpeechTags.match(in: rest, from: index, to: end) {
                        pending.append(contentsOf: rest[index..<tagEnd])
                        index = tagEnd
                    } else {
                        break
                    }
                }
                // 後ろのタグは次の文のもの。行の最後のタグ（ため息など）だけは、この文のもの。
                var next = index
                while next < end {
                    if rest[next].isWhitespace {
                        next += 1
                    } else if case .tag(let tagEnd) = SpeechTags.match(in: rest, from: next, to: end) {
                        next = tagEnd
                    } else {
                        break
                    }
                }
                let lineIsWhole = lineEnd != nil || complete
                if next == end, lineIsWhole {
                    pending.append(contentsOf: rest[index..<next])
                    index = next
                }
                // 末尾では、閉じ括弧やタグなどが続くかもしれない。
                if lineIsWhole || (next < end && SpeechTags.match(in: rest, from: next, to: end) != .incomplete) {
                    settle(force: false)
                }
            }
            if lineEnd != nil {
                pending.append("\n")
                index += 1
                settle(force: false)
            }
        }
        if complete { settle(force: true) }
        consumed += settled
        insideCode = settledInsideCode
        return segments
    }

    private func previous(_ text: String) -> Character? {
        consumed > 0 ? text.dropFirst(consumed - 1).first : nil
    }
}
