PREFIX ex:     <https://example.org/>
PREFIX schema: <https://schema.org/>
PREFIX rdfs:   <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl:    <http://www.w3.org/2002/07/owl#>
PREFIX xsd:    <http://www.w3.org/2001/XMLSchema#>

INSERT DATA {
  GRAPH <urn:travel> {
    ex:pera a schema:Person ;
        rdfs:label "Pera" ;
        schema:worksFor ex:acme .

    ex:mira a schema:Person ;
        rdfs:label "Mira" ;
        schema:worksFor ex:acme .

    ex:acme a schema:Organization ;
        rdfs:label "Acme" ;
        schema:location ex:acmeOffice .

    ex:acmeOffice a schema:Place ; rdfs:label "Acme HQ" .
    ex:bakery a schema:Place ; rdfs:label "Corner Bakery" .

    ex:peraMonday a ex:Trip ;
        ex:traveller ex:pera ;
        ex:destination ex:bakery ;
        ex:date "2026-06-01"^^xsd:date .

    ex:peraTuesday a ex:Trip ;
        ex:traveller ex:pera ;
        ex:destination ex:acmeOffice ;
        ex:date "2026-06-02"^^xsd:date .

    ex:miraTuesday a ex:Trip ;
        ex:traveller ex:mira ;
        ex:destination ex:acmeOffice ;
        ex:date "2026-06-02"^^xsd:date .
  }

  GRAPH <urn:travel-schema> {
    ex:Trip a rdfs:Class ;
        rdfs:label "Trip" ;
        rdfs:comment "A person went to a destination." .

    ex:traveller a owl:ObjectProperty ;
        rdfs:label "Traveller" ;
        rdfs:domain ex:Trip ;
        rdfs:range schema:Person .

    ex:destination a owl:ObjectProperty ;
        rdfs:label "Destination" ;
        rdfs:domain ex:Trip ;
        rdfs:range schema:Place .

    ex:date a owl:DatatypeProperty ;
        rdfs:label "Date" ;
        rdfs:domain ex:Trip ;
        rdfs:range xsd:date .

    schema:Person rdfs:label "Person" .
    schema:worksFor rdfs:label "works for" .

    ex:travellerEmployer a owl:ObjectProperty ;
        owl:propertyChainAxiom (ex:traveller schema:worksFor) .
  }
}
