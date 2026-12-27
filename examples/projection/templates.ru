PREFIX vec: <urn:s3graph:vector:>
INSERT DATA {
  GRAPH <urn:movement> {
    <urn:R1> vec:template "{subject} works for {object}." .
    <urn:R3> vec:template "{<urn:R2>} went to {object}." .
  }
}
