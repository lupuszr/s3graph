PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
INSERT DATA {
  GRAPH <urn:movement> {
    <urn:T1> a rdfs:Class ; rdfs:label "Person" .
    <urn:T2> a rdfs:Class ; rdfs:label "Company" .
    <urn:T3> a rdfs:Class ; rdfs:label "Trip" ; rdfs:comment "A person went to a destination." .
    <urn:R1> a rdf:Property ; rdfs:label "Employer" ; rdfs:comment "The company a person works for." .
    <urn:R2> a rdf:Property ; rdfs:label "Traveller" .
    <urn:R3> a rdf:Property ; rdfs:label "Destination" .
    <urn:R4> a owl:ObjectProperty ; rdfs:label "Traveller employer" ;
        owl:propertyChainAxiom ( <urn:R2> <urn:R1> ) .
    <urn:R2> rdfs:domain <urn:T3> ; rdfs:range <urn:T1> .
    <urn:R3> rdfs:domain <urn:T3> ; rdfs:range <urn:T2> .
  }
  GRAPH <urn:people> {
    <urn:p0> a <urn:T1> ; rdfs:label "Pera" ; <urn:R1> <urn:f0> .
    <urn:p1> a <urn:T1> ; rdfs:label "Mira" ; <urn:R1> <urn:f1> .
    <urn:f0> a <urn:T2> ; rdfs:label "Acme" .
    <urn:f1> a <urn:T2> ; rdfs:label "Red Oak" .
    <urn:e0> a <urn:T3> ; <urn:R2> <urn:p0> ; <urn:R3> <urn:f1> .
    <urn:e1> a <urn:T3> ; <urn:R2> <urn:p0> ; <urn:R3> <urn:f0> .
    <urn:e2> a <urn:T3> ; <urn:R2> <urn:p1> ; <urn:R3> <urn:f0> .
  }
}
