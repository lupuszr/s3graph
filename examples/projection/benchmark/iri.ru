PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA {
  GRAPH <urn:movement> {
    <urn:worksFor> rdfs:domain <urn:Person> ; rdfs:range <urn:Company> .
    <urn:hasHomeCity> rdfs:domain <urn:Person> ; rdfs:range <urn:City> .
    <urn:hasJobTitle> rdfs:domain <urn:Person> .
  }
  GRAPH <urn:people> {
    <urn:a> rdfs:label "Alex" ; <urn:worksFor> <urn:ac> ; <urn:hasHomeCity> <urn:os> ; <urn:hasJobTitle> "Dentist" .
    <urn:b> rdfs:label "Sam" ; <urn:worksFor> <urn:bc> ; <urn:hasHomeCity> <urn:ro> ; <urn:hasJobTitle> "Teacher" .
    <urn:ac> rdfs:label "Northwind" .
    <urn:bc> rdfs:label "Contoso" .
    <urn:os> rdfs:label "Oslo" .
    <urn:ro> rdfs:label "Rome" .
  }
}
