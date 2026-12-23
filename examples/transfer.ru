PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

DELETE { GRAPH <urn:factory> { ?property rdfs:domain <urn:Part> } }
INSERT { GRAPH <urn:archive> { ?property rdfs:domain <urn:Part> } }
WHERE  { GRAPH <urn:factory> { ?property rdfs:domain <urn:Part> } }
