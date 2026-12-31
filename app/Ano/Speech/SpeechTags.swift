import Foundation
import IrodoriTTSV5

/// 返答に入る、話し方のタグ（Irodori-TTS v5）。
///
/// - 話し方タグ `[cheerful, energetic]` は、次の話し方タグまで効く。
/// - 音のタグ `[soft breathy sigh]` や `[pause]` は、その場所で 1 回だけ鳴る。
/// - 範囲タグ `<whisper>…</whisper>` は、囲んだ部分に効く。
enum SpeechTags {
    enum Match: Equatable {
        case none
        /// タグの途中で終わっている。続きが届くまで分からない。
        case incomplete
        case tag(end: Int)
    }

    /// 閉じ括弧の無い `[` で待ち続けないための、タグの長さの上限。
    private static let longest = 80

    /// `text[start]` から始まるタグを、`end` の手前まで調べる。
    static func match(in text: [Character], from start: Int, to end: Int) -> Match {
        guard start < end, text[start] == "[" || text[start] == "<" else { return .none }
        let closer: Character = text[start] == "[" ? "]" : ">"
        let limit = min(end, start + longest)
        guard let last = text[start..<limit].firstIndex(of: closer) else {
            let inside = text[(start + 1)..<limit]
            let possible = inside.allSatisfy { $0.isASCII && ($0.isLetter || " ,.'!?-/".contains($0)) }
            return possible && limit == end ? .incomplete : .none
        }
        let tag = String(text[start...last])
        return IrodoriV5Markup.matches(in: tag) == [tag.startIndex..<tag.endIndex] ? .tag(end: last + 1) : .none
    }

    static func removed(from text: String) -> String {
        var text = text
        for range in IrodoriV5Markup.matches(in: text).reversed() { text.removeSubrange(range) }
        return text
    }
}

/// 文を 1 つずつ合成するときに、前の文から続いているタグを次の文に補う。
struct SpeechTagCarry {
    private var open: [IrodoriV5Scope] = []
    /// 効いている話し方タグ（括弧を含む）。
    private var tone = ""

    /// 続いているタグを頭に付け、範囲タグの開閉をそろえた文。そろっていないと合成が失敗する。
    /// 読む言葉が無ければ nil（タグの効き目は次の文に続く）。
    mutating func apply(to sentence: String) -> String? {
        let inherited = tone
        var output = open.map(\.open).joined()
        var hasWords = false, startsWithTone = false
        var cursor = sentence.startIndex
        func words(until end: String.Index) {
            let words = sentence[cursor..<end]
            if !words.allSatisfy(\.isWhitespace) { hasWords = true }
            output += words
        }
        for range in IrodoriV5Markup.matches(in: sentence) {
            words(until: range.lowerBound)
            cursor = range.upperBound
            let tag = String(sentence[range])
            if tag.hasPrefix("[") {
                output += tag
                if IrodoriV5Markup.tones.contains(where: { "[\($0.value)]" == tag }) {
                    tone = tag
                    if !hasWords { startsWithTone = true }
                }
            } else if let scope = IrodoriV5Scope.allCases.first(where: { $0.open == tag }) {
                open.append(scope)
                output += tag
            } else if let position = open.lastIndex(where: { $0.close == tag }) {
                // 交差した範囲は、内側を閉じてから開き直す。始まりの無い閉じタグは捨てる。
                let inner = open[(position + 1)...]
                output += inner.reversed().map(\.close).joined() + tag + inner.map(\.open).joined()
                open.remove(at: position)
            }
        }
        words(until: sentence.endIndex)
        output += open.reversed().map(\.close).joined()
        guard hasWords else { return nil }
        return ((startsWithTone ? "" : inherited) + output).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
