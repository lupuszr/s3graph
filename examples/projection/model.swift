// Local Apple Natural Language provider. Reads a JSON array of texts on stdin.
import Foundation
import NaturalLanguage

guard let model = NLEmbedding.sentenceEmbedding(for: .english, revision: 1) else {
    fatalError("Install the English sentence embedding revision 1 locally")
}
let texts = try JSONDecoder().decode([String].self, from: FileHandle.standardInput.readDataToEndOfFile())
var vectors = [String: [Float]]()
for text in texts where vectors[text] == nil {
    guard let vector = model.vector(for: text) else { fatalError("Cannot embed text") }
    vectors[text] = vector.map { Float($0) }
}
struct Response: Encodable {
    let model: String
    let dimensions: Int
    let vectors: [String: [Float]]
}
let result = Response(model: "apple.nl.sentence.en.r\(model.revision)", dimensions: model.dimension, vectors: vectors)
FileHandle.standardOutput.write(try JSONEncoder().encode(result))
