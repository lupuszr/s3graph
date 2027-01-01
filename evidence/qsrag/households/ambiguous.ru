PREFIX ex: <https://example.org/>
DELETE DATA { GRAPH ex:people { ex:Robi ex:familyName "Kovacs" } } ;
INSERT DATA { GRAPH ex:people { ex:Robi ex:familyName "Csordas" } }
