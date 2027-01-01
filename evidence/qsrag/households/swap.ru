PREFIX ex: <https://example.org/>
DELETE DATA { GRAPH ex:people {
    ex:Robi ex:familyName "Csordas" .
    ex:Parent0242 ex:familyName "Kovacs" .
} } ;
INSERT DATA { GRAPH ex:people {
    ex:Robi ex:familyName "Kovacs" .
    ex:Parent0242 ex:familyName "Csordas" .
} }
